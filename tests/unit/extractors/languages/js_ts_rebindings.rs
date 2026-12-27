use super::*;
use crate::extractors::languages::{LanguageId, parse_source};

#[test]
fn test_collect_js_rebindings_tracks_assignments_and_stops_at_function_barriers() {
    // Arrange
    let src = concat!(
        "let x = 1;\n",
        "if (cond) { x = 2; }\n",
        "const fn1 = () => { x = 3; };\n",
    );
    let tree = parse_source(LanguageId::TypeScript, src).unwrap();
    let mut out = Vec::new();

    // Act
    collect_js_rebindings(tree.root_node(), src.as_bytes(), &mut out);

    // Assert: only top-level `let x`, `if` rebinding `x = 2`, and `const fn1` are recorded
    let idents: Vec<&str> = out
        .iter()
        .filter_map(|(t, _)| match t {
            JsTarget::Ident(name) | JsTarget::DestructuredDecl(name) => Some(*name),
            JsTarget::Path(_) => None,
        })
        .collect();
    assert_eq!(idents.iter().filter(|&&name| name == "x").count(), 2);
    assert!(idents.contains(&"fn1"));
}

#[test]
fn test_collect_js_rebindings_enforces_shared_depth_bound_without_stack_overflow() {
    // Arrange (Pass 35 #1): deep destructuring default chain (10,000) & deep class static chain (500)
    let deep_destructure = format!(
        "let x, ok = 1;\n{}1{};\n",
        "({a = ".repeat(10_000),
        "} = x)".repeat(10_000)
    );
    let deep_class = format!(
        "let ok = 1;\n{}(ok = 2){};\n",
        "class { static a = ".repeat(500),
        "; }".repeat(500)
    );
    let t1 = parse_source(LanguageId::JavaScript, &deep_destructure).unwrap();
    let t2 = parse_source(LanguageId::JavaScript, &deep_class).unwrap();
    let (mut out1, mut out2) = (Vec::new(), Vec::new());

    // Act: neither stack-overflows, and depth-500 `(ok = 2)` is cut off by shared MAX_AST_DEPTH
    collect_js_rebindings(t1.root_node(), deep_destructure.as_bytes(), &mut out1);
    collect_js_rebindings(t2.root_node(), deep_class.as_bytes(), &mut out2);

    // Assert
    let ok_rebinds = out2
        .iter()
        .filter(|(t, _)| matches!(t, JsTarget::Ident("ok")))
        .count();
    assert_eq!(
        ok_rebinds, 1,
        "depth-500 rebinding bypassed MAX_AST_DEPTH: {ok_rebinds}"
    );
}

#[test]
fn test_js_class_static_block_var_and_fn_do_not_rebind_outer_module_bindings() {
    // Arrange (Pass 36 #8)
    let src = concat!(
        "export let x = 1;\n",
        "export function f() { return 1; }\n",
        "export let y = 1;\n",
        "export class C {\n",
        "    static {\n",
        "        var x = 2;\n",
        "        for (var x in {}) {}\n",
        "        function f() { return 2; }\n",
        "        y = 2;\n",
        "    }\n",
        "}\n",
    );
    let tree = parse_source(LanguageId::TypeScript, src).unwrap();
    let mut out = Vec::new();

    // Act
    collect_js_rebindings(tree.root_node(), src.as_bytes(), &mut out);

    // Assert: `x` and `f` have only their top-level declarations (no static-block rebinding),
    // while `y = 2` inside `static { ... }` DOES record an outer rebinding.
    let count = |name: &str| {
        out.iter()
            .filter(|(t, _)| matches!(t, JsTarget::Ident(n) if *n == name))
            .count()
    };
    assert_eq!(count("x"), 1, "static-block var x leaked to module scope");
    assert_eq!(count("f"), 0, "static-block fn f leaked to module scope");
    assert_eq!(count("y"), 2, "static-block assignment y = 2 missed");
}

#[test]
fn test_ts_block_scoped_using_multi_declarator_does_not_rebind_outer_bindings() {
    // Arrange (Pass 37 #19): TS multi-decl `using a = ..., b = ...` inside block is lexical
    let src = concat!(
        "export let a = 1;\n",
        "export let b = 1;\n",
        "if (true) {\n",
        "    using a = getA(), b = getB();\n",
        "}\n",
    );
    let tree = parse_source(LanguageId::TypeScript, src).unwrap();
    let mut out = Vec::new();

    // Act
    collect_js_rebindings(tree.root_node(), src.as_bytes(), &mut out);

    // Assert
    let count = |name: &str| {
        out.iter()
            .filter(|(t, _)| matches!(t, JsTarget::Ident(n) if *n == name))
            .count()
    };
    assert_eq!(count("a"), 1, "block using a leaked as outer rebinding");
    assert_eq!(count("b"), 1, "block using b leaked as outer rebinding");
}

#[test]
fn test_ts_large_sequence_expression_completes_in_linear_time() {
    use std::fmt::Write as _;
    use std::time::Instant;

    // Arrange (#4): 5,000-element sequence_expression inside a block
    let mut seq = String::with_capacity(5_000 * 10);
    for i in 0..5_000usize {
        if i > 0 {
            seq.push_str(", ");
        }
        write!(seq, "a{i} = {i}").unwrap();
    }
    let src = format!("if (true) {{\n    {seq};\n}}\n");
    let tree = parse_source(LanguageId::TypeScript, &src).unwrap();
    let mut out = Vec::new();

    // Act
    let start = Instant::now();
    collect_js_rebindings(tree.root_node(), src.as_bytes(), &mut out);
    let elapsed = start.elapsed();

    // Assert
    assert_eq!(out.len(), 5_000);
    assert!(
        elapsed.as_millis() < 2_000,
        "5,000-element sequence_expression took too long: {elapsed:?}"
    );
}

#[test]
fn test_js_ts_rebindings_pass42_static_this_subscript_delete_and_block_shadows() {
    use crate::extractors::{LanguageId, parse_source};

    let parse_collect = |lang, src: &str| -> Vec<String> {
        let tree = parse_source(lang, src).unwrap();
        let mut out = Vec::new();
        collect_js_rebindings(tree.root_node(), src.as_bytes(), &mut out);
        out.into_iter()
            .map(|(t, _)| match t {
                JsTarget::Ident(s) | JsTarget::DestructuredDecl(s) => s.to_owned(),
                JsTarget::Path(segs) => {
                    segs.iter().map(AsRef::as_ref).collect::<Vec<_>>().join(".")
                }
            })
            .collect()
    };

    // #15: class static block `this.x`, `this["x"]`, static field `this.x = ...`, computed/string/template subscript,
    // and `delete` all emit matching path/ident targets.
    let ts_src = r#"
class C {
    static x = 1;
    static y = (this.x = 2);
    static {
        this.x = 3;
        this["z"] = 4;
        delete this.w;
        let C = { x: 0 };
        this.x = 5;
        C.x = 6;
    }
}
C["a"] = 1;
C[`b`] = 2;
delete C.c;
delete C["d"];
export default class {
    static k = 1;
    static { this.k = 2; }
}
"#;
    let targets = parse_collect(LanguageId::TypeScript, ts_src);
    assert!(targets.iter().any(|t| t == "C.x"));
    assert!(targets.iter().any(|t| t == "C.z"));
    assert!(targets.iter().any(|t| t == "C.w"));
    assert!(targets.iter().any(|t| t == "C.a"));
    assert!(targets.iter().any(|t| t == "C.b"));
    assert!(targets.iter().any(|t| t == "C.c"));
    assert!(targets.iter().any(|t| t == "C.d"));
    assert!(targets.iter().any(|t| t == "default.k"));
    // `C.x = 6` inside `static { let C = ...; C.x = 6; }` must be suppressed, leaving 3 `C.x` hits (field + two `this.x`).
    assert_eq!(targets.iter().filter(|t| *t == "C.x").count(), 3);

    // #16: block-scoped let/catch/for-let/static-var rebindings stay suppressed, while inner `var` escapes normal blocks.
    let shadow_src = r#"
for (let i = 0; i < 3; i++) { i = 1; }
{ let x = 2; x = 3; }
try { } catch (err) { err = "bad"; }
class S { static { var sv = 2; sv = 3; function fnShadow() {} fnShadow = 1; } }
{ let Obj = { m: 0 }; Obj.m = 2; }
switch (1) { case 1: let sw = 1; sw = 2; break; }
{ var escaped = 1; }
escaped = 2;
"#;
    let shadow_targets = parse_collect(LanguageId::JavaScript, shadow_src);
    for forbidden in ["i", "x", "err", "sv", "fnShadow", "Obj.m", "sw"] {
        assert!(
            !shadow_targets.iter().any(|t| t == forbidden),
            "shadowed local {forbidden:?} should not emit rebinding: {shadow_targets:?}"
        );
    }
    assert_eq!(
        shadow_targets.iter().filter(|t| *t == "escaped").count(),
        2,
        "non-static block `var escaped` must still emit both decl and reassignment: {shadow_targets:?}"
    );
}

#[test]
fn test_js_ts_pass43_static_block_hoisted_var_inside_for_of_and_for_in_shadows_outer() {
    // Arrange (Pass 43 #17)
    let src = concat!(
        "export let y = 1;\n",
        "export let w = 1;\n",
        "export let z = 1;\n",
        "export let k = 1;\n",
        "export let aw = 1;\n",
        "export let outer = 1;\n",
        "export let blockOnly = 1;\n",
        "export class C {\n",
        "    static {\n",
        "        for (const item of items) { var y = 2; }\n",
        "        for (const prop in obj) { var w = 2; }\n",
        "        for (let item of items) var z = 2;\n",
        "        for (var k of items) {}\n",
        "        for await (const item of asyncItems) { var aw = 2; }\n",
        "        for (const item of items) { outer = 2; }\n",
        "        for (const item of items) { let blockOnly = 2; }\n",
        "        blockOnly = 3;\n",
        "        y = 3;\n",
        "        w = 3;\n",
        "        z = 3;\n",
        "        k = 3;\n",
        "        aw = 3;\n",
        "    }\n",
        "}\n",
    );

    for lang in [LanguageId::TypeScript, LanguageId::JavaScript] {
        let tree = parse_source(lang, src).unwrap();
        let mut out = Vec::new();
        collect_js_rebindings(tree.root_node(), src.as_bytes(), &mut out);
        let count = |name: &str| {
            out.iter()
                .filter(|(t, _)| matches!(t, JsTarget::Ident(n) if *n == name))
                .count()
        };
        for shadowed in ["y", "w", "z", "k", "aw"] {
            assert_eq!(
                count(shadowed),
                1,
                "{lang:?}: static-block hoisted var {shadowed} inside for..in/of leaked to module scope"
            );
        }
        assert_eq!(
            count("outer"),
            2,
            "{lang:?}: unshadowed outer assignment inside for..of missed"
        );
        assert_eq!(
            count("blockOnly"),
            2,
            "{lang:?}: lexical let inside for..of body must not shadow outer static-block assignment"
        );
    }
}
