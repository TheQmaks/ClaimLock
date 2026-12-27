use crate::extractors::languages::{LanguageId, parse_source};

use super::{
    classify_js_decl_rhs_dynamic_import, classify_js_decl_rhs_require,
    collect_ts_using_assignments, extract_cjs_require_target, extract_js_dynamic_import_rhs_target,
    extract_ts_import_dep_target, has_js_lexical_for_kind, is_ts_using_part,
};

#[test]
fn ts_multi_declarator_using_collects_all_assignments() {
    let src = "function f() { using a = getA(), b = getB(); }";
    let tree = parse_source(LanguageId::TypeScript, src).expect("parse");
    let block = tree
        .root_node()
        .child(0)
        .unwrap()
        .child_by_field_name("body")
        .unwrap();
    let stmt = block.named_child(0).unwrap();
    let assigns = collect_ts_using_assignments(stmt);
    assert_eq!(assigns.len(), 2);
}

#[test]
fn bare_for_of_has_no_lexical_for_kind() {
    let src = "function f() { for (x of xs) {} }";
    let tree = parse_source(LanguageId::JavaScript, src).expect("parse");
    let block = tree
        .root_node()
        .child(0)
        .unwrap()
        .child_by_field_name("body")
        .unwrap();
    let stmt = block.named_child(0).unwrap();
    assert!(!has_js_lexical_for_kind(stmt));
}

#[test]
fn top_level_and_scoped_decl_rhs_require_classified() {
    let src = "const a = require('./a'); function f() { using b = require('./b'); }";
    let tree = parse_source(LanguageId::TypeScript, src).expect("parse");
    let top_decl = tree
        .root_node()
        .named_child(0)
        .unwrap()
        .named_child(0)
        .unwrap();
    let top_call = top_decl.child_by_field_name("value").unwrap();
    assert!(matches!(
        classify_js_decl_rhs_require(top_call, src.as_bytes()),
        Some(super::JsDeclRhsRequire::TopLevel(_))
    ));
}

#[test]
fn ts_chained_import_type_and_rhs_member_chains_preserve_all_property_names() {
    // Arrange (#6)
    let src = concat!(
        "export type T1 = import('./m').First.Second.Third;\n",
        "export type T2 = typeof import('./m').Foo.Bar;\n",
        "const v1: import('./m').Foo.Bar = 1 as any;\n",
        "const v2 = (await import('./m')).First.Second.Third;\n",
        "const v3 = require('./m').First.Second.Third;\n",
    );
    let tree = parse_source(LanguageId::TypeScript, src).unwrap();
    let root = tree.root_node();

    let mut calls = Vec::new();
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        if n.kind() == "call_expression" {
            calls.push(n);
        }
        let start = stack.len();
        let mut cur = n.walk();
        stack.extend(n.children(&mut cur));
        stack[start..].reverse();
    }
    let bytes = src.as_bytes();
    let t1_call = calls[0];
    let t2_call = calls[1];
    let v1_call = calls[2];
    let v2_val = root
        .named_child(3)
        .unwrap()
        .named_child(0)
        .unwrap()
        .child_by_field_name("value")
        .unwrap();
    let v3_val = root
        .named_child(4)
        .unwrap()
        .named_child(0)
        .unwrap()
        .child_by_field_name("value")
        .unwrap();

    // Act & Assert
    assert_eq!(
        extract_ts_import_dep_target(t1_call, bytes).as_deref(),
        Some("./m.First.Second.Third")
    );
    assert_eq!(
        extract_ts_import_dep_target(t2_call, bytes).as_deref(),
        Some("./m.Foo.Bar")
    );
    assert_eq!(
        extract_ts_import_dep_target(v1_call, bytes).as_deref(),
        Some("./m.Foo.Bar")
    );
    assert_eq!(
        extract_js_dynamic_import_rhs_target(v2_val, bytes).as_deref(),
        Some("./m.First.Second.Third")
    );
    assert_eq!(
        extract_cjs_require_target(v3_val, bytes).as_deref(),
        Some("./m.First.Second.Third")
    );
}

#[test]
fn classify_js_decl_rhs_dynamic_import_distinguishes_top_level_scoped_and_standalone() {
    // Arrange (#15)
    let src = concat!(
        "const h = (await import('./top')).helper;\n",
        "async function f() {\n",
        "    const { a } = await import('./scoped');\n",
        "    return await import('./standalone');\n",
        "}\n",
    );
    let tree = parse_source(LanguageId::TypeScript, src).unwrap();
    let mut import_calls = Vec::new();
    let mut stack = vec![tree.root_node()];
    while let Some(n) = stack.pop() {
        if n.kind() == "call_expression" {
            import_calls.push(n);
        }
        let start = stack.len();
        let mut cur = n.walk();
        stack.extend(n.children(&mut cur));
        stack[start..].reverse();
    }

    // Act & Assert
    let bytes = src.as_bytes();
    assert!(matches!(
        classify_js_decl_rhs_dynamic_import(import_calls[0], bytes),
        Some(super::JsDeclRhsRequire::TopLevel(_))
    ));
    assert!(matches!(
        classify_js_decl_rhs_dynamic_import(import_calls[1], bytes),
        Some(super::JsDeclRhsRequire::Scoped)
    ));
    assert!(classify_js_decl_rhs_dynamic_import(import_calls[2], bytes).is_none());
}

#[test]
fn is_ts_using_part_detects_multi_declarator_without_flattening_non_using_sequences() {
    // Arrange (#4)
    let src = "function f() { using a = x(), b = y(); c = 1, d = 2; }";
    let tree = parse_source(LanguageId::TypeScript, src).unwrap();
    let mut assigns = Vec::new();
    let mut stack = vec![tree.root_node()];
    while let Some(n) = stack.pop() {
        if n.kind() == "assignment_expression" {
            assigns.push(n);
        }
        let start = stack.len();
        let mut cur = n.walk();
        stack.extend(n.children(&mut cur));
        stack[start..].reverse();
    }

    // Act & Assert
    assert_eq!(assigns.len(), 4);
    assert!(is_ts_using_part(assigns[0]));
    assert!(is_ts_using_part(assigns[1]));
    assert!(!is_ts_using_part(assigns[2]));
    assert!(!is_ts_using_part(assigns[3]));
}

#[test]
fn test_js_ts_using_pass42_decodes_escaped_and_template_module_specifiers() {
    let src = r#"
const a = require("./\u{6d}od");
const b = await import("./\u{64}ep");
const c = await import(`./\u0066oo`);
"#;
    let tree = parse_source(LanguageId::JavaScript, src).unwrap();
    let root = tree.root_node();
    let val0 = root
        .named_child(0)
        .unwrap()
        .named_child(0)
        .unwrap()
        .child_by_field_name("value")
        .unwrap();
    assert_eq!(
        extract_cjs_require_target(val0, src.as_bytes()).as_deref(),
        Some("./mod")
    );
    let val1 = root
        .named_child(1)
        .unwrap()
        .named_child(0)
        .unwrap()
        .child_by_field_name("value")
        .unwrap();
    assert_eq!(
        extract_js_dynamic_import_rhs_target(val1, src.as_bytes()).as_deref(),
        Some("./dep")
    );
    let val2 = root
        .named_child(2)
        .unwrap()
        .named_child(0)
        .unwrap()
        .child_by_field_name("value")
        .unwrap();
    assert_eq!(
        extract_js_dynamic_import_rhs_target(val2, src.as_bytes()).as_deref(),
        Some("./foo")
    );
}

fn find_first_call(node: tree_sitter::Node<'_>) -> Option<tree_sitter::Node<'_>> {
    let mut stack = vec![node];
    while let Some(n) = stack.pop() {
        if n.kind() == "call_expression" {
            return Some(n);
        }
        let start = stack.len();
        let mut cur = n.walk();
        stack.extend(n.named_children(&mut cur));
        stack[start..].reverse();
    }
    None
}

fn collect_var_inits<'t>(
    root: tree_sitter::Node<'t>,
    bytes: &[u8],
) -> Vec<(String, tree_sitter::Node<'t>, tree_sitter::Node<'t>)> {
    let mut inits = Vec::new();
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        if n.kind() == "variable_declarator" {
            let name = n
                .child_by_field_name("name")
                .unwrap()
                .utf8_text(bytes)
                .unwrap()
                .to_owned();
            let value = n.child_by_field_name("value").unwrap();
            inits.push((name, n, value));
        }
        let start = stack.len();
        let mut cur = n.walk();
        stack.extend(n.named_children(&mut cur));
        stack[start..].reverse();
    }
    inits
}

#[test]
fn test_js_ts_pass45_subscript_require_and_dynamic_import() {
    use crate::extractors::languages::JsDeclRhsRequire;

    let src = concat!(
        "const a = require('./mod')['run'];\n",
        "const b = require('./mod')[`stop`];\n",
        "const c = require('./mod')[0];\n",
        "const d = require('./mod').sub['leaf'];\n",
        "const e = require('./mod')[dynKey];\n",
        "const f = (await import('./esm'))['run'];\n",
        "const g = (await import('./esm')).sub[`leaf`];\n",
        "const h = (await import('./esm'))[dynKey];\n",
        "async function inside() {\n",
        "    const x = require('./sc')['m'];\n",
        "    const y = (await import('./sc2'))['m'];\n",
        "    return [x, y];\n",
        "}\n",
    );
    let tree = parse_source(LanguageId::TypeScript, src).unwrap();
    let bytes = src.as_bytes();
    let inits = collect_var_inits(tree.root_node(), bytes);
    let find = |k: &str| {
        let &(_, _, val) = inits.iter().find(|(n, _, _)| n == k).unwrap();
        (val, find_first_call(val).unwrap())
    };

    for (k, expected_target) in [
        ("a", "./mod.run"),
        ("b", "./mod.stop"),
        ("c", "./mod.0"),
        ("d", "./mod.sub.leaf"),
    ] {
        let (rhs, call) = find(k);
        assert!(matches!(
            classify_js_decl_rhs_require(call, bytes),
            Some(JsDeclRhsRequire::TopLevel(n)) if n.id() == rhs.id()
        ));
        assert_eq!(
            extract_cjs_require_target(rhs, bytes).as_deref(),
            Some(expected_target)
        );
    }

    // Dynamic subscript key must NOT be misclassified as destructured RHS or drop require().
    let (rhs_e, call_e) = find("e");
    assert!(classify_js_decl_rhs_require(call_e, bytes).is_none());
    assert!(extract_cjs_require_target(rhs_e, bytes).is_none());

    for (k, expected_target) in [("f", "./esm.run"), ("g", "./esm.sub.leaf")] {
        let (rhs, call) = find(k);
        assert!(matches!(
            classify_js_decl_rhs_dynamic_import(call, bytes),
            Some(JsDeclRhsRequire::TopLevel(n)) if n.id() == rhs.id()
        ));
        assert_eq!(
            extract_js_dynamic_import_rhs_target(rhs, bytes).as_deref(),
            Some(expected_target)
        );
    }

    let (rhs_h, call_h) = find("h");
    assert!(classify_js_decl_rhs_dynamic_import(call_h, bytes).is_none());
    assert!(extract_js_dynamic_import_rhs_target(rhs_h, bytes).is_none());

    let (_, call_x) = find("x");
    assert!(matches!(
        classify_js_decl_rhs_require(call_x, bytes),
        Some(JsDeclRhsRequire::Scoped)
    ));
    let (_, call_y) = find("y");
    assert!(matches!(
        classify_js_decl_rhs_dynamic_import(call_y, bytes),
        Some(JsDeclRhsRequire::Scoped)
    ));
}

#[test]
fn test_ts_pass47_commented_sequence_expression_scales_linearly() {
    use std::fmt::Write as _;
    use std::time::{Duration, Instant};

    use crate::extractors::languages::js_ts_rebindings::collect_js_rebindings;
    use crate::extractors::treesitter::{ParsedSource, extract_from_tree_cached};
    use crate::models::SliceKind;

    const N: usize = 4_000;
    let mut comments = String::with_capacity(N * 9);
    let mut assigns = String::with_capacity(N * 10);
    for i in 0..=N {
        write!(comments, "/*c{i}*/").unwrap();
        if i > 0 {
            assigns.push(',');
        }
        write!(assigns, "a{i}=1").unwrap();
    }
    let top_src = format!("({comments}{assigns});\nexport function f() {{ return 1; }}\n");
    let block_src = format!("if (true) {{ ({comments}{assigns}); }}\n");
    let destr_src = format!(
        "({comments}{});\n",
        (0..=N)
            .map(|i| format!("[a{i}]=1"))
            .collect::<Vec<_>>()
            .join(",")
    );

    let max_elapsed = if cfg!(debug_assertions) {
        Duration::from_millis(500)
    } else {
        Duration::from_millis(100)
    };

    // Exact #3 repro: signature extraction on `a.ts#f`
    let top_tree = parse_source(LanguageId::TypeScript, &top_src).unwrap();
    let parsed = ParsedSource::new(LanguageId::TypeScript, top_src, top_tree);
    let start = Instant::now();
    let sig = extract_from_tree_cached(&parsed, Some("f"), SliceKind::Signature, "a.ts#f").unwrap();
    let sig_elapsed = start.elapsed();
    assert!(
        sig_elapsed < max_elapsed,
        "commented sequence signature took too long: {sig_elapsed:?}"
    );
    assert!(sig.canonical.contains("function f"), "{}", sig.canonical);

    // Block-scoped and top-level destructured commented sequences must also stay linear
    for (label, src) in [("block", &block_src), ("destr", &destr_src)] {
        let tree = parse_source(LanguageId::TypeScript, src).unwrap();
        let mut out = Vec::new();
        let t0 = Instant::now();
        collect_js_rebindings(tree.root_node(), src.as_bytes(), &mut out);
        let elapsed = t0.elapsed();
        assert_eq!(out.len(), N + 1, "{label}: unexpected rebinding count");
        assert!(
            elapsed < max_elapsed,
            "{label} commented sequence took too long: {elapsed:?}"
        );
    }

    // Leading comments before a TS `using` sequence must still classify every element as `using`
    let using_src = "function g() { /*c0*//*c1*/ using x = getX(), y = getY(); c = 1, d = 2; }";
    let using_tree = parse_source(LanguageId::TypeScript, using_src).unwrap();
    let mut seqs = Vec::new();
    let mut stack = vec![using_tree.root_node()];
    while let Some(n) = stack.pop() {
        if n.kind() == "sequence_expression" {
            seqs.push(n);
        }
        let start = stack.len();
        let mut cur = n.walk();
        stack.extend(n.children(&mut cur));
        stack[start..].reverse();
    }
    assert_eq!(seqs.len(), 2);
    let using_items = super::collect_seq_or_await_items(seqs[0], 0);
    assert_eq!(using_items.len(), 2);
    assert!(using_items.iter().all(|&(_, _, is_using)| is_using));
    let plain_items = super::collect_seq_or_await_items(seqs[1], 0);
    assert_eq!(plain_items.len(), 2);
    assert!(plain_items.iter().all(|&(_, _, is_using)| !is_using));
}

fn assert_ts_linear_perf_cases(
    cases: &[(&str, &str, Option<&str>, crate::models::SliceKind, &str)],
    n: usize,
) {
    use std::time::{Duration, Instant};

    use crate::extractors::treesitter::{ParsedSource, extract_from_tree_cached};

    let max_elapsed = if cfg!(debug_assertions) {
        Duration::from_secs(2)
    } else {
        Duration::from_millis(100)
    };
    for &(label, src, sel, slice, expected) in cases {
        let tree = parse_source(LanguageId::TypeScript, src).unwrap();
        let parsed = ParsedSource::new(LanguageId::TypeScript, src.to_owned(), tree);
        let t0 = Instant::now();
        let ev = extract_from_tree_cached(&parsed, sel, slice, label).unwrap();
        let elapsed = t0.elapsed();
        assert!(
            elapsed < max_elapsed,
            "{label} (N={n}) exceeded linear budget: {elapsed:?}"
        );
        if !expected.is_empty() {
            assert!(
                ev.canonical.contains(expected)
                    || ev.snapshot.as_deref().is_some_and(|s| s.contains(expected)),
                "{label}: missing {expected} in {ev:?}"
            );
        }
    }
}

fn comment_padding(n: usize) -> String {
    use std::fmt::Write as _;

    let mut comments = String::with_capacity(n * 9);
    for i in 0..=n {
        write!(comments, "/*c{i}*/").unwrap();
    }
    comments
}

#[test]
fn test_ts_pass48_comment_padded_using_scales_linearly() {
    use std::fmt::Write as _;

    use crate::models::SliceKind;

    let n = if cfg!(debug_assertions) { 4_000 } else { 8_000 };
    let comments = comment_padding(n);
    let mut using_decls = String::with_capacity(n * 10);
    for i in 0..=n {
        if i > 0 {
            using_decls.push(',');
        }
        write!(using_decls, "a{i}=f()").unwrap();
    }
    let using_in_fn = format!("export function g() {{ {comments} using {using_decls}; }}\n");
    let using_at_top =
        format!("{comments} using {using_decls};\nexport function f() {{ return 1; }}\n");
    let using_req_in_fn = format!(
        "export function g() {{ {comments} using a0=require('./m'),{}; }}\n",
        (1..=n)
            .map(|i| format!("a{i}=f()"))
            .collect::<Vec<_>>()
            .join(",")
    );

    assert_ts_linear_perf_cases(
        &[
            (
                "using_fn_deps",
                &using_in_fn,
                Some("g"),
                SliceKind::Deps,
                "call:f",
            ),
            (
                "using_fn_sig",
                &using_in_fn,
                Some("g"),
                SliceKind::Signature,
                "function g",
            ),
            (
                "using_fn_body",
                &using_in_fn,
                Some("g"),
                SliceKind::Body,
                "using",
            ),
            ("using_file_deps", &using_in_fn, None, SliceKind::Deps, ""),
            (
                "using_top_sig",
                &using_at_top,
                Some("f"),
                SliceKind::Signature,
                "function f",
            ),
            ("using_top_file", &using_at_top, None, SliceKind::Deps, ""),
            (
                "using_req_fn",
                &using_req_in_fn,
                Some("g"),
                SliceKind::Deps,
                "import:./m",
            ),
        ],
        n,
    );
}

#[test]
fn test_ts_pass48_comment_padded_expr_stmts_and_decorators_scale_linearly() {
    use std::fmt::Write as _;

    use crate::models::SliceKind;

    let n = if cfg!(debug_assertions) { 4_000 } else { 8_000 };
    let comments = comment_padding(n);
    let mut expr_stmts = String::with_capacity(n * 8);
    let mut paren_stmts = String::with_capacity(n * 10);
    let mut empty_stmts = String::with_capacity(n + 2);
    let mut array_elems = String::with_capacity(n * 6);
    for i in 0..=n {
        write!(expr_stmts, "x{i};").unwrap();
        write!(paren_stmts, "(x{i});").unwrap();
        empty_stmts.push(';');
        write!(array_elems, "x{i},").unwrap();
    }
    let last_ident = format!("x{n}");
    let expr_in_fn = format!(
        "import {{ x0 }} from './mod';\nexport function g() {{ {comments} {expr_stmts} }}\n"
    );
    let paren_in_fn = format!(
        "import {{ x0 }} from './mod';\nexport function g() {{ {comments} {paren_stmts} }}\n"
    );
    let empty_in_fn = format!("export function g() {{ {comments} {empty_stmts} }}\n");
    let array_in_fn = format!("export function g() {{ {comments} return [{array_elems}]; }}\n");
    let dec_in_fn = format!(
        "import {{ x0 }} from './mod';\nexport function g() {{ {comments} @x0 class C {{ {comments} @x0 m() {{}} }} return C; }}\n"
    );

    assert_ts_linear_perf_cases(
        &[
            (
                "expr_fn_deps",
                &expr_in_fn,
                Some("g"),
                SliceKind::Deps,
                "import:./mod.x0",
            ),
            (
                "expr_fn_sig",
                &expr_in_fn,
                Some("g"),
                SliceKind::Signature,
                "function g",
            ),
            (
                "expr_fn_body",
                &expr_in_fn,
                Some("g"),
                SliceKind::Body,
                &last_ident,
            ),
            (
                "paren_fn_deps",
                &paren_in_fn,
                Some("g"),
                SliceKind::Deps,
                "import:./mod.x0",
            ),
            (
                "empty_fn_body",
                &empty_in_fn,
                Some("g"),
                SliceKind::Body,
                "function g",
            ),
            (
                "array_fn_body",
                &array_in_fn,
                Some("g"),
                SliceKind::Body,
                &last_ident,
            ),
            (
                "dec_fn_deps",
                &dec_in_fn,
                Some("g"),
                SliceKind::Deps,
                "import:./mod.x0",
            ),
        ],
        n,
    );
}

#[test]
fn test_ts_pass49_comment_padded_await_using_require_scales_linearly() {
    use std::fmt::Write as _;
    use std::time::{Duration, Instant};

    use crate::extractors::treesitter::{ParsedSource, extract_from_tree_cached};
    use crate::models::SliceKind;

    const C: usize = 10_000;
    const N: usize = 1_500;
    let comments = comment_padding(C);
    let mut decls = String::with_capacity(N * 20);
    for i in 0..=N {
        if i > 0 {
            decls.push(',');
        }
        write!(decls, "a{i}=require(\"./m\")").unwrap();
    }
    let src = format!("async function f() {{ await {comments} using {decls}; }}\n");
    let tree = parse_source(LanguageId::TypeScript, &src).unwrap();
    let parsed = ParsedSource::new(LanguageId::TypeScript, src, tree);

    let max_elapsed = if cfg!(debug_assertions) {
        Duration::from_secs(2)
    } else {
        Duration::from_millis(100)
    };
    let t0 = Instant::now();
    let ev = extract_from_tree_cached(&parsed, Some("f"), SliceKind::Deps, "a.ts#f").unwrap();
    let elapsed = t0.elapsed();
    assert!(
        elapsed < max_elapsed,
        "comment-padded await using require (C={C}, N={N}) exceeded budget: {elapsed:?}"
    );
    assert_eq!(ev.canonical, "call:require\nimport:./m");

    // Non-await comment-padded `using` must also stay linear during symbol indexing.
    let mut plain_decls = String::with_capacity(N * 8);
    for i in 0..=N {
        if i > 0 {
            plain_decls.push(',');
        }
        write!(plain_decls, "b{i}=1").unwrap();
    }
    let top_src = format!("{comments} using {plain_decls};\nexport function h() {{}}\n");
    let top_tree = parse_source(LanguageId::TypeScript, &top_src).unwrap();
    let top_parsed = ParsedSource::new(LanguageId::TypeScript, top_src, top_tree);
    let t1 = Instant::now();
    let sig =
        extract_from_tree_cached(&top_parsed, Some("h"), SliceKind::Signature, "a.ts#h").unwrap();
    let sig_elapsed = t1.elapsed();
    assert!(
        sig_elapsed < max_elapsed,
        "comment-padded plain using signature (C={C}, N={N}) exceeded budget: {sig_elapsed:?}"
    );
    assert!(sig.canonical.contains("function h"));
}
