use super::*;
use crate::extractors::languages::{LanguageId, parse_source};

#[test]
fn test_js_scope_bindings_preserves_hoisted_var_order_and_tracks_shadows() {
    // Arrange
    let src = concat!(
        "function f(paramA) {\n",
        "    if (flag) { var x = require('./first'); }\n",
        "    var x = require('./second');\n",
        "    const [first] = require('./pair');\n",
        "    const { 0: k } = require('./indexed');\n",
        "    let plain = 1;\n",
        "    return x.run();\n",
        "}\n",
    );
    let tree = parse_source(LanguageId::JavaScript, src).unwrap();
    let fn_node = tree.root_node().named_child(0).unwrap();
    let body = fn_node.child_by_field_name("body").unwrap();

    // Act
    let bindings = extract_js_scope_bindings(body, true, false, src.as_bytes());

    // Assert
    assert!(!bindings.exhausted);
    assert_eq!(bindings.map.get("x").map(String::as_str), Some("./first"));
    assert_eq!(
        bindings.multi_map.get("x").cloned(),
        Some(vec!["./first".to_owned(), "./second".to_owned()])
    );
    assert_eq!(
        bindings.map.get("k").map(String::as_str),
        Some("./indexed.0")
    );
    assert!(bindings.all.contains("./first"));
    assert!(bindings.all.contains("./second"));
    assert!(bindings.all.contains("./pair"));
    assert!(bindings.shadowed.contains("paramA"));
    assert!(bindings.shadowed.contains("first"));
    assert!(bindings.shadowed.contains("plain"));
}

#[test]
fn test_js_var_require_precedes_hoisted_function_declaration_binding() {
    // Arrange (#41.1)
    let src = "function f() {\n    var h = require('./other');\n    function h() { return 1; }\n    return h();\n}\n";
    let tree = parse_source(LanguageId::JavaScript, src).unwrap();
    let fn_node = tree.root_node().named_child(0).unwrap();
    let body = fn_node.child_by_field_name("body").unwrap();

    // Act
    let bindings = extract_js_scope_bindings(body, true, false, src.as_bytes());

    // Assert
    assert_eq!(bindings.map.get("h").map(String::as_str), Some("./other"));
    assert!(!bindings.shadowed.contains("h"));
}

#[test]
fn test_js_ts_scope_pass42_import_alias_and_dotted_namespace_shadow_require_and_locals() {
    // #13 & #37: import_alias and dotted namespaces/modules must shadow `require`.
    let shadows_req = [
        "namespace NS { export const Req = 1; }\nimport require = NS.Req;\n",
        "namespace NS { export const Req = 1; }\nexport import require = NS.Req;\n",
        "namespace require.sub {}\n",
        "namespace require.sub.deep {}\n",
        "module require.sub {}\n",
        "declare namespace require.sub {}\n",
    ];
    for src in shadows_req {
        let tree = parse_source(LanguageId::TypeScript, src).unwrap();
        assert!(
            js_root_shadows_require(tree.root_node(), src.as_bytes()),
            "expected root require shadow for: {src}"
        );
    }

    // Namespace-scoped `export import require = NS.Req;` shadows inside that namespace without poisoning root.
    let ns_req = "namespace M { export import require = NS.Req; }\n";
    let ns_tree = parse_source(LanguageId::TypeScript, ns_req).unwrap();
    assert!(!js_root_shadows_require(
        ns_tree.root_node(),
        ns_req.as_bytes()
    ));
    let m_body = ns_tree
        .root_node()
        .named_child(0)
        .unwrap()
        .named_child(0)
        .unwrap()
        .child_by_field_name("body")
        .unwrap();
    let m_bindings = extract_js_scope_bindings(m_body, false, false, ns_req.as_bytes());
    assert!(m_bindings.shadowed.contains("require"));
    assert!(m_bindings.type_shadowed.contains("require"));

    // String-literal ambient module must still NOT shadow `require`.
    for src in [
        "declare module \"require\" {}\n",
        "declare module \"foo\" {}\n",
    ] {
        let tree = parse_source(LanguageId::TypeScript, src).unwrap();
        assert!(
            !js_root_shadows_require(tree.root_node(), src.as_bytes()),
            "string module must not shadow require: {src}"
        );
    }

    // Scope bindings: dotted `namespace A.B {}`, `import Foo = NS.Foo`, and `export import Bar = NS.Bar`
    // populate both `shadowed` and `type_shadowed` inside namespace/function scope bodies.
    let scoped_src = "\
namespace Outer {
    namespace A.B.C { export const v = 1; }
    declare namespace D.E { export type T = number; }
    import Foo = A.B;
    export import Bar = require('./mod');
}
";
    let tree = parse_source(LanguageId::TypeScript, scoped_src).unwrap();
    let root = tree.root_node();
    let ns_decl = root.named_child(0).unwrap().named_child(0).unwrap();
    let body = ns_decl.child_by_field_name("body").unwrap();
    let bindings = extract_js_scope_bindings(body, false, false, scoped_src.as_bytes());
    for expected in ["A", "D", "Foo", "Bar"] {
        assert!(
            bindings.shadowed.contains(expected),
            "expected value shadow for {expected:?} in {:?}",
            bindings.shadowed
        );
        assert!(
            bindings.type_shadowed.contains(expected),
            "expected type shadow for {expected:?} in {:?}",
            bindings.type_shadowed
        );
    }
}

#[test]
fn test_js_ts_pass46_fn_conditional_var_preserves_and_accumulates_require_bindings() {
    let parse_body_bindings = |src: &str| {
        let tree = parse_source(LanguageId::JavaScript, src).unwrap();
        let fn_node = tree.root_node().named_child(0).unwrap();
        let body = fn_node.child_by_field_name("body").unwrap();
        extract_js_scope_bindings(body, true, false, src.as_bytes())
    };

    // Conditional non-require `var` keeps prior `require` binding intact.
    let f1 = parse_body_bindings(concat!(
        "function f1(cond) {\n",
        "    var db = require('./db-a');\n",
        "    if (cond) { var db = () => 'mock'; }\n",
        "    return db.run();\n",
        "}\n",
    ));
    assert_eq!(f1.map.get("db").map(String::as_str), Some("./db-a"));
    assert!(f1.multi_map.is_empty());

    // Conditional `var` `require` accumulates both targets in `multi_map`.
    let f2 = parse_body_bindings(concat!(
        "function f2(cond) {\n",
        "    var db = require('./db-a');\n",
        "    if (cond) { var db = require('./db-b'); }\n",
        "    return db.run();\n",
        "}\n",
    ));
    assert_eq!(f2.map.get("db").map(String::as_str), Some("./db-a"));
    assert_eq!(
        f2.multi_map.get("db").cloned(),
        Some(vec!["./db-a".to_owned(), "./db-b".to_owned()])
    );

    // `try`/`catch`/`finally`/`switch`/`while`/`do`/`for` and bare blocks soundly retain prior `var` requires.
    let try_catch = parse_body_bindings(concat!(
        "function fc(x) {\n",
        "    var a = require('./a1');\n",
        "    try { var a = require('./a2'); } catch (e) { var a = require('./a3'); }\n",
        "    var b = require('./b1');\n",
        "    try {} finally { var b = () => 1; }\n",
        "    var c = require('./c1');\n",
        "    switch (x) { case 1: var c = require('./c2'); break; }\n",
        "    var d = require('./d1');\n",
        "    if (x) { for (var d of [1]) {} }\n",
        "    var e = require('./e1');\n",
        "    for (var e of [1]) {}\n",
        "    if (x) { var m = () => 1; }\n",
        "}\n",
    ));
    assert_eq!(
        try_catch.multi_map.get("a").cloned(),
        Some(vec![
            "./a1".to_owned(),
            "./a2".to_owned(),
            "./a3".to_owned()
        ])
    );
    assert_eq!(try_catch.map.get("b").map(String::as_str), Some("./b1"));
    assert!(!try_catch.shadowed.contains("b"));
    assert_eq!(
        try_catch.multi_map.get("c").cloned(),
        Some(vec!["./c1".to_owned(), "./c2".to_owned()])
    );
    assert_eq!(try_catch.map.get("d").map(String::as_str), Some("./d1"));
    assert_eq!(try_catch.map.get("e").map(String::as_str), Some("./e1"));
    assert!(!try_catch.shadowed.contains("e"));
    assert!(try_catch.shadowed.contains("m"));

    // Later unconditional non-require `var` retains prior `require` targets in flow-insensitive frame.
    let retained = parse_body_bindings(concat!(
        "function fc2(cond) {\n",
        "    var db = require('./db-a');\n",
        "    if (cond) { var db = require('./db-b'); }\n",
        "    var db = () => 'mock';\n",
        "    return db.run();\n",
        "}\n",
    ));
    assert_eq!(retained.map.get("db").map(String::as_str), Some("./db-a"));
    assert_eq!(
        retained.multi_map.get("db").cloned(),
        Some(vec!["./db-a".to_owned(), "./db-b".to_owned()])
    );
    assert!(!retained.shadowed.contains("db"));
}

#[test]
fn test_js_ts_pass47_var_early_return_finally_with_and_for_in_preserve_require_bindings() {
    let parse_body = |src: &str| {
        let tree = parse_source(LanguageId::JavaScript, src).unwrap();
        let fn_node = tree.root_node().named_child(0).unwrap();
        let body = fn_node.child_by_field_name("body").unwrap();
        extract_js_scope_bindings(body, true, false, src.as_bytes())
    };

    // #11: early return / labeled break / finally before later `var x = ...`
    let early_ret_req = parse_body(concat!(
        "function f(cond) {\n",
        "    if (cond) { var x = require('./m1'); return x.run(); }\n",
        "    var x = require('./m2');\n",
        "    return x.run();\n",
        "}\n",
    ));
    assert_eq!(
        early_ret_req.multi_map.get("x").cloned(),
        Some(vec!["./m1".to_owned(), "./m2".to_owned()])
    );

    let early_ret_other = parse_body(concat!(
        "function f(cond) {\n",
        "    if (cond) { var x = require('./m1'); return x.run(); }\n",
        "    var x = getOther();\n",
        "    return x.run();\n",
        "}\n",
    ));
    assert_eq!(
        early_ret_other.map.get("x").map(String::as_str),
        Some("./m1")
    );
    assert!(!early_ret_other.shadowed.contains("x"));

    let labeled_break = parse_body(concat!(
        "function f(cond) {\n",
        "    lbl: { if (cond) { var x = require('./m1'); break lbl; } }\n",
        "    var x = getOther();\n",
        "    return x.run();\n",
        "}\n",
    ));
    assert_eq!(labeled_break.map.get("x").map(String::as_str), Some("./m1"));

    let try_finally_req = parse_body(concat!(
        "function f() {\n",
        "    try { var x = require('./m1'); return x.fromTry(); }\n",
        "    finally { var x = require('./m2'); }\n",
        "}\n",
    ));
    assert_eq!(
        try_finally_req.multi_map.get("x").cloned(),
        Some(vec!["./m1".to_owned(), "./m2".to_owned()])
    );

    let try_finally_other = parse_body(concat!(
        "function f() {\n",
        "    try { var x = require('./m1'); return x.fromTry(); }\n",
        "    finally { var x = getOther(); }\n",
        "}\n",
    ));
    assert_eq!(
        try_finally_other.map.get("x").map(String::as_str),
        Some("./m1")
    );
}

#[test]
fn test_js_ts_pass47_with_and_for_in_of_preserve_require_bindings() {
    let parse_body = |src: &str| {
        let tree = parse_source(LanguageId::JavaScript, src).unwrap();
        let fn_node = tree.root_node().named_child(0).unwrap();
        let body = fn_node.child_by_field_name("body").unwrap();
        extract_js_scope_bindings(body, true, false, src.as_bytes())
    };

    // #12: `with (obj)` body must not erase outer `var x = require('./m1')`
    let with_req = parse_body(concat!(
        "function f(obj) {\n",
        "    var x = require('./m1');\n",
        "    with (obj) { var x = require('./m2'); }\n",
        "    return x.run();\n",
        "}\n",
    ));
    assert_eq!(
        with_req.multi_map.get("x").cloned(),
        Some(vec!["./m1".to_owned(), "./m2".to_owned()])
    );

    let with_other = parse_body(concat!(
        "function f(obj) {\n",
        "    var x = require('./m1');\n",
        "    with (obj) { var x = getOther(); }\n",
        "    return x.run();\n",
        "}\n",
    ));
    assert_eq!(with_other.map.get("x").map(String::as_str), Some("./m1"));

    // #25: `for (var x of/in ...)` leaves `x` intact when iterable is empty, but still shadows outer imports
    let for_of_keep = parse_body(concat!(
        "function f(items) {\n",
        "    var x = require('./m1');\n",
        "    for (var x of items) { return x.inLoop(); }\n",
        "    return x.after();\n",
        "}\n",
    ));
    assert_eq!(for_of_keep.map.get("x").map(String::as_str), Some("./m1"));
    assert!(!for_of_keep.shadowed.contains("x"));

    let for_in_shadow = parse_body(concat!(
        "function f(obj) {\n",
        "    for (var x in obj) {}\n",
        "    return x();\n",
        "}\n",
    ));
    assert!(!for_in_shadow.map.contains_key("x"));
    assert!(for_in_shadow.shadowed.contains("x"));
}
