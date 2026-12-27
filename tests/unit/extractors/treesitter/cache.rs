use std::fmt::Write as _;
use std::sync::PoisonError;
use std::time::{Duration, Instant};

use super::*;
use crate::extractors::languages::{LanguageId, parse_source};
use crate::extractors::treesitter::{extract_compact_from_tree_cached, extract_from_tree_cached};
use crate::models::{IssueKind, SliceKind};

fn parse_cached(lang: LanguageId, src: String) -> ParsedSource {
    let tree = parse_source(lang, &src).unwrap();
    ParsedSource::new(lang, src, tree)
}

fn memo_len(parsed: &ParsedSource) -> usize {
    parsed
        .extracted_memo
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .len()
}

#[test]
fn test_tree_memo_key_coalesces_java_multifield_go_multivar_and_go_const_continuations() {
    // Arrange: Java multi-field, Go multi-var, and Go non-iota const continuations
    let java_fields = (0..400usize)
        .map(|i| format!("f{i} = {i}"))
        .collect::<Vec<_>>()
        .join(", ");
    let java_src = format!("public class C {{\n    public int {java_fields};\n}}\n");
    let go_names = (0..400usize)
        .map(|i| format!("v{i}"))
        .collect::<Vec<_>>()
        .join(", ");
    let go_inits = (0..400usize)
        .map(|i| i.to_string())
        .collect::<Vec<_>>()
        .join(", ");
    let go_vars = format!("package p\nvar {go_names} = {go_inits}\n");
    let args = (0..1_500usize)
        .map(|i| i.to_string())
        .collect::<Vec<_>>()
        .join(",");
    let mut go_consts = format!("package p\nconst (\n    A = f({args})\n");
    for i in 0..200usize {
        writeln!(go_consts, "    B{i}").unwrap();
    }
    go_consts.push_str(")\n");

    let java_parsed = parse_cached(LanguageId::Java, java_src);
    let go_var_parsed = parse_cached(LanguageId::Go, go_vars);
    let go_const_parsed = parse_cached(LanguageId::Go, go_consts);

    // Act
    let start = Instant::now();
    for slice in [SliceKind::Body, SliceKind::Signature, SliceKind::Deps] {
        for i in 0..400usize {
            let j_sel = format!("C.f{i}");
            extract_compact_from_tree_cached(&java_parsed, Some(&j_sel), slice, &j_sel).unwrap();
            let g_sel = format!("v{i}");
            extract_compact_from_tree_cached(&go_var_parsed, Some(&g_sel), slice, &g_sel).unwrap();
        }
    }
    for i in 0..200usize {
        let sel = format!("B{i}");
        extract_compact_from_tree_cached(&go_const_parsed, Some(&sel), SliceKind::Value, &sel)
            .unwrap();
    }
    let elapsed = start.elapsed();

    // Assert: each shared declaration coalesced to 1 memo entry per slice, finishing well under 1s
    assert_eq!(memo_len(&java_parsed), 3);
    assert_eq!(memo_len(&go_var_parsed), 3);
    assert_eq!(memo_len(&go_const_parsed), 1);
    assert!(
        elapsed < Duration::from_secs(5),
        "coalesced shared declarations took too long: {elapsed:?}"
    );
}

#[test]
fn test_subtree_memoization_accelerates_go_iota_continuations_and_ts_shared_decorators() {
    // Arrange: Go iota continuation with 1,500-arg RHS + TS shared 1,500-arg export decorator
    let args = (0..1_500usize)
        .map(|i| i.to_string())
        .collect::<Vec<_>>()
        .join(",");
    let mut go_src =
        format!("package p\nimport \"fmt\"\nconst (\n    A = iota + fmt.Sprint({args})\n");
    for i in 0..80usize {
        writeln!(go_src, "    B{i}").unwrap();
    }
    go_src.push_str(")\n");

    let mut ts_src = format!("import {{ dec }} from \"./d\";\n@dec({args})\nexport const ");
    for i in 0..80usize {
        if i > 0 {
            ts_src.push_str(", ");
        }
        write!(ts_src, "a{i} = {i}").unwrap();
    }
    ts_src.push_str(";\n");

    let go_parsed = ParsedSource::new(
        LanguageId::Go,
        go_src.clone(),
        parse_source(LanguageId::Go, &go_src).unwrap(),
    );
    let ts_parsed = ParsedSource::new(
        LanguageId::TypeScript,
        ts_src.clone(),
        parse_source(LanguageId::TypeScript, &ts_src).unwrap(),
    );

    // Act
    let start = Instant::now();
    let b0_val = extract_from_tree_cached(&go_parsed, Some("B0"), SliceKind::Value, "B0").unwrap();
    let b1_val = extract_from_tree_cached(&go_parsed, Some("B1"), SliceKind::Value, "B1").unwrap();
    for i in 0..80usize {
        let sel = format!("B{i}");
        for slice in [
            SliceKind::Value,
            SliceKind::Body,
            SliceKind::Signature,
            SliceKind::Deps,
        ] {
            extract_compact_from_tree_cached(&go_parsed, Some(&sel), slice, &sel).unwrap();
        }
        let ts_sel = format!("a{i}");
        for slice in [SliceKind::Body, SliceKind::Signature, SliceKind::Deps] {
            extract_compact_from_tree_cached(&ts_parsed, Some(&ts_sel), slice, &ts_sel).unwrap();
        }
    }
    let elapsed = start.elapsed();

    // Assert: distinct iota values produce distinct canonical signatures and stay fast
    assert_ne!(b0_val.sig, b1_val.sig);
    assert!(b0_val.canonical.contains("(iota 1)"));
    assert!(b1_val.canonical.contains("(iota 2)"));
    assert!(
        elapsed < Duration::from_secs(10),
        "subtree-memoized Go iota & TS decorator extraction took too long: {elapsed:?}"
    );
}

#[test]
fn test_extraction_budget_visit_and_materialized_byte_limits_fail_closed() {
    // Arrange
    let src = "pub fn f() -> i32 { 1 }\n";
    let parsed = parse_cached(LanguageId::Rust, src.to_owned());
    let mut visit_budget = ExtractionBudget::for_node(parsed.root_node());
    let mut byte_budget = ExtractionBudget::for_node(parsed.root_node());

    // Act
    visit_budget
        .charge_visits(MAX_AST_NODE_VISITS_PER_EXTRACTION, "a.rs#f")
        .unwrap();
    let visit_err = visit_budget.charge_visits(1, "a.rs#f").unwrap_err();

    byte_budget
        .charge_bytes(MAX_TREE_MATERIALIZED_BYTES_PER_EXTRACTION, "a.rs#f")
        .unwrap();
    let byte_err = byte_budget.charge_bytes(1, "a.rs#f").unwrap_err();

    // Assert
    assert!(matches!(
        visit_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ref detail,
            ..
        } if detail.contains("node visits")
    ));
    assert!(matches!(
        byte_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ref detail,
            ..
        } if detail.contains("materialized bytes")
    ));
}

#[test]
fn test_extraction_budget_scales_for_large_trees_and_nested_claims_are_order_independent() {
    // Arrange: large valid Python tree with nested classes A -> B -> C -> D whose cumulative
    // multi-claim visits would previously exhaust a single file-wide counter depending on order.
    let mut big_py = String::with_capacity(3_000_000);
    big_py.push_str(
        "class A:\n    class B:\n        class C:\n            class D:\n                DATA = [\n",
    );
    for _ in 0..130_000usize {
        big_py.push_str("                    1,\n");
    }
    big_py.push_str("                ]\n");

    let parsed_fwd = parse_cached(LanguageId::Python, big_py.clone());
    let parsed_rev = parse_cached(LanguageId::Python, big_py);
    let root_budget = ExtractionBudget::for_node(parsed_fwd.root_node());
    assert!(root_budget.max_visits > MAX_AST_NODE_VISITS_PER_EXTRACTION);
    assert!(root_budget.max_bytes > MAX_TREE_MATERIALIZED_BYTES_PER_EXTRACTION);

    let selectors: [Option<&str>; 6] = [
        None,
        Some("A"),
        Some("A.B"),
        Some("A.B.C"),
        Some("A.B.C.D"),
        Some("A.B.C.D.DATA"),
    ];

    // Act: extract all nested targets in forward and reverse orders on fresh ParsedSource instances
    let fwd_sigs: Vec<String> = selectors
        .iter()
        .map(|&sel| {
            extract_compact_from_tree_cached(&parsed_fwd, sel, SliceKind::Body, "big.py")
                .unwrap()
                .sig
        })
        .collect();
    let mut rev_sigs: Vec<String> = selectors
        .iter()
        .rev()
        .map(|&sel| {
            extract_compact_from_tree_cached(&parsed_rev, sel, SliceKind::Body, "big.py")
                .unwrap()
                .sig
        })
        .collect();
    rev_sigs.reverse();

    // Assert: every claim succeeds in both orders with identical signatures
    assert_eq!(fwd_sigs, rev_sigs);
    assert!(fwd_sigs.iter().all(|sig| sig.starts_with("sha256:")));
}

#[test]
fn test_shared_subtree_fanout_guard_rejects_quadratic_shared_prefix_expansion() {
    // Arrange: one ~50 KiB decorator shared across 1,400 TypeScript variables (> 64 MiB fanout).
    let payload = "x".repeat(50_000);
    let mut ts_src = format!("@dec(\"{payload}\")\nexport const ");
    for i in 0..1_400usize {
        if i > 0 {
            ts_src.push_str(", ");
        }
        write!(ts_src, "v{i} = {i}").unwrap();
    }
    ts_src.push_str(";\n");
    let parsed = parse_cached(LanguageId::TypeScript, ts_src);

    // Act
    let err =
        extract_compact_from_tree_cached(&parsed, Some("v0"), SliceKind::Body, "fanout.ts#v0")
            .unwrap_err();
    let exists =
        extract_compact_from_tree_cached(&parsed, Some("v0"), SliceKind::Exists, "fanout.ts#v0")
            .unwrap();

    // Assert: deterministic fail-closed on body, while (exists) still works
    assert!(matches!(
        err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ref detail,
            ..
        } if detail.contains("fanout budget")
    ));
    assert!(exists.sig.starts_with("sha256:"));
}

#[test]
fn test_shared_subtree_fanout_blocks_go_multiname_const_and_is_claim_order_independent() {
    // Arrange: Go multi-name const continuation (A, B = 1, <100KB>; C0, D0; ... C699, D699)
    let payload = "x".repeat(100_000);
    let mut multi_src = format!("package p\nconst (\n    A, B = 1, \"{payload}\"\n");
    for i in 0..700usize {
        writeln!(multi_src, "    C{i}, D{i}").unwrap();
    }
    multi_src.push_str(")\n");

    let mut single_src = format!("package p\nconst (\n    A = \"{payload}\"\n");
    for i in 0..700usize {
        writeln!(single_src, "    C{i}").unwrap();
    }
    single_src.push_str(")\n");

    let multi_parsed = parse_cached(LanguageId::Go, multi_src);
    let single_a_first = parse_cached(LanguageId::Go, single_src.clone());
    let single_cont_first = parse_cached(LanguageId::Go, single_src);

    // Act: query D0 on multi-name const AND query [A, C0] vs [C0, A] on single-name const
    let d0_val_err =
        extract_compact_from_tree_cached(&multi_parsed, Some("D0"), SliceKind::Value, "m.go#D0")
            .unwrap_err();
    let d0_body_err =
        extract_compact_from_tree_cached(&multi_parsed, Some("D0"), SliceKind::Body, "m.go#D0")
            .unwrap_err();
    let _a_ok =
        extract_compact_from_tree_cached(&single_a_first, Some("A"), SliceKind::Value, "c.go#A")
            .unwrap();
    let c0_after_a_err =
        extract_compact_from_tree_cached(&single_a_first, Some("C0"), SliceKind::Value, "c.go#C0")
            .unwrap_err();
    let c0_first_err = extract_compact_from_tree_cached(
        &single_cont_first,
        Some("C0"),
        SliceKind::Value,
        "c.go#C0",
    )
    .unwrap_err();

    // Assert: multi-name D0 and continuation C0 fail closed deterministically regardless of order
    for err in [d0_val_err, d0_body_err, c0_after_a_err, c0_first_err] {
        assert!(
            matches!(
                err,
                ClaimLockError::TargetResolution {
                    kind: IssueKind::Broken,
                    ref detail,
                    ..
                } if detail.contains("fanout budget")
            ),
            "expected fanout budget error, got {err:?}"
        );
    }
}

#[test]
fn test_shared_prefix_slice_fanout_rejects_many_small_decorators_and_go_value_is_fast() {
    // Arrange (H1a): 2,000 small (<256 B) decorators shared across 4,000 TS symbols (>64 MiB)
    let mut ts_src = String::new();
    for _ in 0..2_000 {
        ts_src.push_str("@d(\"1234567890123456\")\n");
    }
    ts_src.push_str("export const ");
    for i in 0..4_000usize {
        if i > 0 {
            ts_src.push_str(", ");
        }
        write!(ts_src, "v{i} = 1").unwrap();
    }
    ts_src.push_str(";\n");
    let ts_parsed = parse_cached(LanguageId::TypeScript, ts_src);

    // Arrange (H1b): 3,000 `//go:a` directives preceding 400 Go consts queried via `(value)`
    let mut go_src = String::from("package p\n");
    for _ in 0..3_000 {
        go_src.push_str("//go:a\n");
    }
    let names = (0..400)
        .map(|i| format!("v{i}"))
        .collect::<Vec<_>>()
        .join(", ");
    let vals = (0..400)
        .map(|i| i.to_string())
        .collect::<Vec<_>>()
        .join(", ");
    writeln!(go_src, "const {names} = {vals}").unwrap();
    let go_parsed = parse_cached(LanguageId::Go, go_src);

    // Act
    let ts_start = Instant::now();
    let ts_err =
        extract_compact_from_tree_cached(&ts_parsed, Some("v0"), SliceKind::Body, "h1.ts#v0")
            .unwrap_err();
    let ts_elapsed = ts_start.elapsed();

    let go_start = Instant::now();
    for i in 0..400usize {
        let sel = format!("v{i}");
        let ev =
            extract_compact_from_tree_cached(&go_parsed, Some(&sel), SliceKind::Value, "h1.go")
                .unwrap();
        assert!(ev.sig.starts_with("sha256:"));
    }
    let go_elapsed = go_start.elapsed();

    // Assert
    assert!(
        matches!(
            ts_err,
            ClaimLockError::TargetResolution {
                kind: IssueKind::Broken,
                ref detail,
                ..
            } if detail.contains("fanout budget")
        ),
        "expected fanout budget rejection on small split decorators, got {ts_err:?}"
    );
    assert!(
        ts_elapsed < Duration::from_secs(10),
        "TS shared slice fanout check took too long: {ts_elapsed:?}"
    );
    assert!(
        go_elapsed < Duration::from_secs(10),
        "Go (value) extraction with 3,000 shared directives took too long: {go_elapsed:?}"
    );
}
