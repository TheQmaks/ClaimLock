use std::fmt::Write as _;

use crate::errors::ClaimLockError;
use crate::extractors::languages::{LanguageId, parse_source};
use crate::extractors::treesitter::{ParsedSource, extract_from_tree_cached};
use crate::models::{IssueKind, SliceKind};

#[test]
fn test_go_deps_memory_amplification_fails_closed_under_extraction_budget() {
    // Arrange (#1): 50 KB Go import path x 1,500 distinct calls (~75 MB) must fail closed
    // under the 64 MiB ExtractionBudget without allocating the full canonical output.
    let huge_pkg = "a".repeat(50_000);
    let mut src = format!("package p\nimport p \"{huge_pkg}\"\nfunc Big() {{\n");
    for i in 0..1_500usize {
        writeln!(src, "    p.F{i}()").unwrap();
    }
    src.push_str("}\n");
    let parsed = ParsedSource::new(
        LanguageId::Go,
        src.clone(),
        parse_source(LanguageId::Go, &src).unwrap(),
    );

    // Act
    let err =
        extract_from_tree_cached(&parsed, Some("Big"), SliceKind::Deps, "big.go#Big").unwrap_err();

    // Assert
    assert!(
        matches!(
            err,
            ClaimLockError::TargetResolution {
                kind: IssueKind::Broken,
                ref detail,
                ..
            } if detail.contains("materialized bytes")
        ),
        "expected ExtractionBudget materialized-bytes error, got: {err:?}"
    );
}

#[test]
fn test_rust_fn_nested_mods_and_super_chain_amplification_fail_closed() {
    // Arrange (#1a): 100 nested `mod`s inside `pub fn outer()` with a `super::` re-export chain.
    let mut deep_src = String::from("use root_pkg::seed;\npub fn outer() {\n");
    for i in 0..100usize {
        writeln!(deep_src, "mod m{i} {{ use super::seed::seg{i} as seed;").unwrap();
    }
    deep_src.push_str("fn leaf() { seed::run(); }\n");
    for _ in 0..100usize {
        deep_src.push_str("}\n");
    }
    deep_src.push_str("}\n");

    // Arrange (#1b): 20 nested `mod`s (within nesting limit) amplifying path length past 64 KiB.
    let seg = "s".repeat(4_000);
    let mut amp_src = format!("use {seg}::seed;\npub fn outer() {{\n");
    for i in 0..20usize {
        writeln!(amp_src, "mod m{i} {{ use super::seed::{seg} as seed;").unwrap();
    }
    amp_src.push_str("fn leaf() { seed::run(); }\n");
    for _ in 0..20usize {
        amp_src.push_str("}\n");
    }
    amp_src.push_str("}\n");

    let deep_parsed = ParsedSource::new(
        LanguageId::Rust,
        deep_src.clone(),
        parse_source(LanguageId::Rust, &deep_src).unwrap(),
    );
    let amp_parsed = ParsedSource::new(
        LanguageId::Rust,
        amp_src.clone(),
        parse_source(LanguageId::Rust, &amp_src).unwrap(),
    );

    // Act
    let deep_err = extract_from_tree_cached(
        &deep_parsed,
        Some("outer"),
        SliceKind::Deps,
        "deep.rs#outer",
    )
    .unwrap_err();
    let amp_err =
        extract_from_tree_cached(&amp_parsed, Some("outer"), SliceKind::Deps, "amp.rs#outer")
            .unwrap_err();

    // Assert: both fail closed cleanly as Broken targets
    assert!(
        matches!(
            deep_err,
            ClaimLockError::TargetResolution {
                kind: IssueKind::Broken,
                ref detail,
                ..
            } if detail.contains("nesting depth")
        ),
        "expected scope depth error, got: {deep_err:?}"
    );
    assert!(
        matches!(
            amp_err,
            ClaimLockError::TargetResolution {
                kind: IssueKind::Broken,
                ref detail,
                ..
            } if detail.contains("extraction budget") || detail.contains("materialized bytes")
        ),
        "expected path/byte budget error, got: {amp_err:?}"
    );
}

#[test]
fn test_rust_sub_path_cap_many_calls_and_subtree_cache_replay_charge_byte_budget() {
    // Arrange (#1c): Rust 40 KB import (under 64 KiB single-path cap) fanned out across 1,800
    // distinct calls (~72 MB) must fail closed under the 64 MiB ExtractionBudget.
    let big_mod = "m".repeat(40_000);
    let mut rs_src = format!("use {big_mod} as p;\npub fn fanout() {{\n");
    for i in 0..1_800usize {
        writeln!(rs_src, "    p::f{i}();").unwrap();
    }
    rs_src.push_str("}\n");
    let rs_parsed = ParsedSource::new(
        LanguageId::Rust,
        rs_src.clone(),
        parse_source(LanguageId::Rust, &rs_src).unwrap(),
    );

    // Arrange (#1d): Cached Go const continuation replay must fail closed identically on both
    // the cold miss (A) and warm hit (B) when inherited RHS (~40 MB) + canonical (~40 MB) > 64 MiB.
    let huge_pkg = "b".repeat(50_000);
    let mut go_src = format!("package p\nimport p \"{huge_pkg}\"\nconst (\n    A = f(");
    for i in 0..800usize {
        if i > 0 {
            go_src.push_str(", ");
        }
        write!(go_src, "p.F{i}()").unwrap();
    }
    go_src.push_str(")\n    B\n)\n");
    let go_parsed = ParsedSource::new(
        LanguageId::Go,
        go_src.clone(),
        parse_source(LanguageId::Go, &go_src).unwrap(),
    );

    // Act
    let rs_err = extract_from_tree_cached(&rs_parsed, Some("fanout"), SliceKind::Deps, "rs#fanout")
        .unwrap_err();
    let go_cold_err =
        extract_from_tree_cached(&go_parsed, Some("A"), SliceKind::Deps, "go#A").unwrap_err();
    let go_warm_err =
        extract_from_tree_cached(&go_parsed, Some("B"), SliceKind::Deps, "go#B").unwrap_err();

    // Assert
    for err in [rs_err, go_cold_err, go_warm_err] {
        assert!(
            matches!(
                err,
                ClaimLockError::TargetResolution {
                    kind: IssueKind::Broken,
                    ref detail,
                    ..
                } if detail.contains("materialized bytes")
            ),
            "expected materialized-bytes error, got: {err:?}"
        );
    }
}

#[test]
fn test_js_ts_pass46_multi_import_distinct_suffix_fanout_trips_extraction_budget() {
    const M: usize = 2_000;
    const S: usize = 1_200;

    let mut root_src = String::with_capacity(M * 32 + S * 12);
    root_src.push_str("var x = require('m0');\n");
    for i in 1..M {
        writeln!(root_src, "if (c) {{ var x = require('m{i}'); }}").unwrap();
    }
    root_src.push_str("export function f() {\n");
    for j in 0..S {
        writeln!(root_src, "    x.s{j}();").unwrap();
    }
    root_src.push_str("}\n");

    let mut fn_src = String::with_capacity(M * 36 + S * 12);
    fn_src.push_str("export function f(c) {\n    var x = require('m0');\n");
    for i in 1..M {
        writeln!(fn_src, "    if (c) {{ var x = require('m{i}'); }}").unwrap();
    }
    for j in 0..S {
        writeln!(fn_src, "    x.s{j}();").unwrap();
    }
    fn_src.push_str("}\n");

    for (label, src) in [("root", root_src), ("fn", fn_src)] {
        let parsed = ParsedSource::new(
            LanguageId::JavaScript,
            src.clone(),
            parse_source(LanguageId::JavaScript, &src).unwrap(),
        );
        let err = extract_from_tree_cached(&parsed, Some("f"), SliceKind::Deps, label).unwrap_err();
        assert!(
            matches!(
                err,
                ClaimLockError::TargetResolution {
                    kind: IssueKind::Broken,
                    ref detail,
                    ..
                } if detail.contains("node visits") || detail.contains("materialized bytes")
            ),
            "{label}: expected ExtractionBudget error, got: {err:?}"
        );
    }
}

#[test]
fn test_pass49_comment_padded_deps_scale_linearly_across_languages() {
    use std::time::{Duration, Instant};

    const C: usize = 4_000;
    const N: usize = 1_000;

    let mut hash_comments = String::with_capacity(C * 8);
    let mut block_comments = String::with_capacity(C * 9);
    for i in 0..C {
        writeln!(hash_comments, "#c{i}").unwrap();
        write!(block_comments, "/*c{i}*/").unwrap();
    }
    let idents: Vec<String> = (0..N).map(|i| format!("a{i}")).collect();
    let joined_comma = idents.join(", ");

    let py_src =
        format!("import m\ndef f():\n    return ({hash_comments} {joined_comma}, m.run)\n");
    let java_src = format!(
        "import pkg.Helper;\nclass C {{ void f() {{ Helper.run({block_comments} {joined_comma}); }} }}\n"
    );
    let go_src = format!(
        "package p\nimport \"m\"\nfunc f() {{ _ = m.Run({block_comments} {joined_comma}) }}\n"
    );
    let rs_src =
        format!("use m::foo;\nfn f() {{ let _ = ({block_comments} {joined_comma}, foo); }}\n");

    let max_elapsed = if cfg!(debug_assertions) {
        Duration::from_secs(5)
    } else {
        Duration::from_millis(100)
    };
    for (label, lang, src, sym, expected) in [
        ("py", LanguageId::Python, py_src, "f", "import:m"),
        (
            "java",
            LanguageId::Java,
            java_src,
            "C.f",
            "call:pkg.Helper.run",
        ),
        ("go", LanguageId::Go, go_src, "f", "call:m.Run"),
        ("rust", LanguageId::Rust, rs_src, "f", "import:m::foo"),
    ] {
        let parsed = ParsedSource::new(lang, src.clone(), parse_source(lang, &src).unwrap());
        let t0 = Instant::now();
        let ev = extract_from_tree_cached(&parsed, Some(sym), SliceKind::Deps, label).unwrap();
        let elapsed = t0.elapsed();
        assert!(
            elapsed < max_elapsed,
            "{label} comment-padded deps (C={C}, N={N}) exceeded linear budget: {elapsed:?}"
        );
        assert!(
            ev.canonical.contains(expected),
            "{label}: expected {expected} in {}",
            ev.canonical
        );
    }
}

#[test]
fn test_pass49_dep_ancestor_state_preserves_python_and_rust_skipped_parents() {
    // Python PEP 695 default param, comprehension binding, class `del`/`with`/chained assign.
    let py_src = concat!(
        "from mod import Foo, Bar, Baz\n",
        "def gen[T](x=Foo):\n",
        "    return [Baz for Baz in [x, Bar]]\n",
        "class C:\n",
        "    a = b = Foo\n",
        "    del (a, b)\n",
        "    with (Bar() as Foo):\n",
        "        z = Foo\n",
    );
    let py_parsed = ParsedSource::new(
        LanguageId::Python,
        py_src.to_owned(),
        parse_source(LanguageId::Python, py_src).unwrap(),
    );
    let gen_deps = extract_from_tree_cached(&py_parsed, Some("gen"), SliceKind::Deps, "a.py#gen")
        .unwrap()
        .canonical;
    assert!(gen_deps.contains("import:mod.Foo"), "{gen_deps}");
    assert!(gen_deps.contains("import:mod.Bar"), "{gen_deps}");
    assert!(!gen_deps.contains("import:mod.Baz"), "{gen_deps}");

    let cls_deps = extract_from_tree_cached(&py_parsed, Some("C"), SliceKind::Deps, "a.py#C")
        .unwrap()
        .canonical;
    assert!(cls_deps.contains("import:mod.Foo"), "{cls_deps}");
    assert!(cls_deps.contains("import:mod.Bar"), "{cls_deps}");

    // Rust `#[doc = MY_CONST]` value expression keeps exact `attribute` parent.
    let rs_src = "use m::MY_CONST;\n#[doc = MY_CONST]\nfn f() {}\n";
    let rs_parsed = ParsedSource::new(
        LanguageId::Rust,
        rs_src.to_owned(),
        parse_source(LanguageId::Rust, rs_src).unwrap(),
    );
    let rs_deps = extract_from_tree_cached(&rs_parsed, Some("f"), SliceKind::Deps, "a.rs#f")
        .unwrap()
        .canonical;
    assert!(rs_deps.contains("import:m::MY_CONST"), "{rs_deps}");
}

fn pass50_linear_budget() -> std::time::Duration {
    if cfg!(debug_assertions) {
        std::time::Duration::from_secs(5)
    } else {
        std::time::Duration::from_millis(50)
    }
}

fn make_pass50_comments(c: usize) -> (String, String) {
    let mut hash = String::with_capacity(c * 5);
    let mut block = String::with_capacity(c * 6);
    for _ in 0..c {
        hash.push_str("#x\n");
        block.push_str("/*a*/");
    }
    (hash, block)
}

#[test]
fn test_pass50_java_wildcard_comment_padded_scales_linearly() {
    use std::time::Instant;

    const C: usize = 5_000;
    const N: usize = 1_000;
    let (_, block) = make_pass50_comments(C);
    let params: String = (0..N)
        .map(|i| format!("int a{i}"))
        .collect::<Vec<_>>()
        .join(", ");
    let args: String = (0..N)
        .map(|i| format!("a{i}"))
        .collect::<Vec<_>>()
        .join(", ");
    let obj_params: String = (0..N)
        .map(|i| format!("A a{i}"))
        .collect::<Vec<_>>()
        .join(", ");
    let field_args: String = (0..N)
        .map(|i| format!("a{i}.x"))
        .collect::<Vec<_>>()
        .join(", ");

    let call_src = format!(
        "import java.util.*;\nimport static pkg.Util.*;\nclass A {{\n    void g(int... x) {{}}\n    void f({params}) {{ g({block} {args}); }}\n}}\n"
    );
    let field_src = format!(
        "import java.util.*;\nimport static pkg.Util.*;\nclass A {{\n    int x;\n    void g(Object... v) {{}}\n    @Deprecated\n    void f({obj_params}) {{ g({block} java.util.Collections.EMPTY_LIST, {field_args}); }}\n}}\n"
    );

    let budget = pass50_linear_budget();
    for (label, src) in [("java_wc_call", call_src), ("java_wc_field", field_src)] {
        let parsed = ParsedSource::new(
            LanguageId::Java,
            src.clone(),
            parse_source(LanguageId::Java, &src).unwrap(),
        );
        let t0 = Instant::now();
        let ev = extract_from_tree_cached(&parsed, Some("A.f"), SliceKind::Deps, label).unwrap();
        let elapsed = t0.elapsed();
        assert!(
            elapsed < budget,
            "{label} (C={C}, N={N}) exceeded linear budget {budget:?}: {elapsed:?}"
        );
        assert!(
            !ev.canonical.contains("java.util.*") && !ev.canonical.contains("pkg.Util.*"),
            "{label} falsely retained wildcard imports: {}",
            ev.canonical
        );
    }
}

#[test]
fn test_pass50_python_dotted_import_comment_padded_scales_linearly() {
    use std::time::Instant;

    const C: usize = 5_000;
    const N: usize = 1_000;
    let (hash, _) = make_pass50_comments(C);
    let args: String = (0..N)
        .map(|i| format!("a{i}"))
        .collect::<Vec<_>>()
        .join(", ");

    let top_src = format!("import os.path\ndef f():\n    g(\n{hash} {args}, os.path.sep)\n");
    let cond_src =
        format!("if cond:\n    import os.path\ndef f():\n    g(\n{hash} {args}, os.path.sep)\n");

    let budget = pass50_linear_budget();
    for (label, src) in [("py_dotted", top_src), ("py_cond_dotted", cond_src)] {
        let parsed = ParsedSource::new(
            LanguageId::Python,
            src.clone(),
            parse_source(LanguageId::Python, &src).unwrap(),
        );
        let t0 = Instant::now();
        let ev = extract_from_tree_cached(&parsed, Some("f"), SliceKind::Deps, label).unwrap();
        let elapsed = t0.elapsed();
        assert!(
            elapsed < budget,
            "{label} (C={C}, N={N}) exceeded linear budget {budget:?}: {elapsed:?}"
        );
        assert!(
            ev.canonical.contains("import:os.path"),
            "{label} missing import:os.path in {}",
            ev.canonical
        );
    }
}

#[test]
fn test_pass50_binding_patterns_comment_padded_scale_linearly() {
    use std::time::Instant;

    const C: usize = 5_000;
    const N: usize = 1_000;
    let (hash, block) = make_pass50_comments(C);
    let idents: String = (0..N)
        .map(|i| format!("a{i}"))
        .collect::<Vec<_>>()
        .join(", ");

    let rs_src = format!(
        "use m::{{Foo, a0}};\nfn f(x: ()) {{ let ({block} ({idents})) = x; let _ = Foo; }}\n"
    );
    let py_assign_src =
        format!("import m\nimport a0\ndef f(x):\n    (\n{hash} ({idents})) = x\n    return m\n");
    let py_match_nested_src = format!(
        "import m\nimport a0\ndef f(x):\n    match x:\n        case (\n{hash} ({idents})):\n            return m\n"
    );
    let py_match_flat_src = format!(
        "import m\nimport a0\ndef f(x):\n    match x:\n        case (\n{hash} {idents}):\n            return m\n"
    );

    let budget = pass50_linear_budget();
    for (label, lang, src, expected, forbidden) in [
        (
            "rs_let_pat",
            LanguageId::Rust,
            rs_src,
            "import:m::Foo",
            "import:m::a0",
        ),
        (
            "py_assign_pat",
            LanguageId::Python,
            py_assign_src,
            "import:m",
            "import:a0",
        ),
        (
            "py_match_nested",
            LanguageId::Python,
            py_match_nested_src,
            "import:m",
            "import:a0",
        ),
        (
            "py_match_flat",
            LanguageId::Python,
            py_match_flat_src,
            "import:m",
            "import:a0",
        ),
    ] {
        let parsed = ParsedSource::new(lang, src.clone(), parse_source(lang, &src).unwrap());
        let t0 = Instant::now();
        let ev = extract_from_tree_cached(&parsed, Some("f"), SliceKind::Deps, label).unwrap();
        let elapsed = t0.elapsed();
        assert!(
            elapsed < budget,
            "{label} (C={C}, N={N}) exceeded linear budget {budget:?}: {elapsed:?}"
        );
        assert!(
            ev.canonical.contains(expected),
            "{label} missing {expected} in {}",
            ev.canonical
        );
        assert!(
            !ev.canonical.contains(forbidden),
            "{label} falsely emitted binding {forbidden} in {}",
            ev.canonical
        );
    }
}

#[test]
fn test_pass50_java_instanceof_record_pattern_comment_padded_scales_linearly() {
    use std::time::Instant;

    const C: usize = 5_000;
    const N: usize = 1_000;
    let (_, block) = make_pass50_comments(C);
    let components: String = (0..N)
        .map(|i| format!("String s{i}"))
        .collect::<Vec<_>>()
        .join(", ");

    let plain_src = format!(
        "import pkg.R;\nclass A {{\n    void f(Object o) {{ if (o instanceof R({block} {components})) {{}} }}\n}}\n"
    );
    let scoped_src = format!(
        "import pkg.R;\nimport static pkg.S.s0;\nimport static pkg.S.*;\nclass A {{\n    void f(Object o) {{ if (o instanceof R({block} {components})) {{ s0.length(); }} }}\n    void g(Object o) {{ if (o instanceof R({block} {components})) {{}} s0.length(); }}\n}}\n"
    );

    let budget = pass50_linear_budget();
    for (label, src, sym, expect_s0) in [
        ("java_inst_plain", plain_src.as_str(), "A.f", false),
        ("java_inst_shadowed", scoped_src.as_str(), "A.f", false),
        ("java_inst_after_if", scoped_src.as_str(), "A.g", true),
    ] {
        let parsed = ParsedSource::new(
            LanguageId::Java,
            src.to_owned(),
            parse_source(LanguageId::Java, src).unwrap(),
        );
        let t0 = Instant::now();
        let ev = extract_from_tree_cached(&parsed, Some(sym), SliceKind::Deps, label).unwrap();
        let elapsed = t0.elapsed();
        assert!(
            elapsed < budget,
            "{label} (C={C}, N={N}) exceeded linear budget {budget:?}: {elapsed:?}"
        );
        assert!(
            ev.canonical.contains("import:pkg.R"),
            "{label} missing import:pkg.R in {}",
            ev.canonical
        );
        assert_eq!(
            ev.canonical.contains("pkg.S"),
            expect_s0,
            "{label} unexpected pkg.S retention (expected {expect_s0}): {}",
            ev.canonical
        );
    }
}
