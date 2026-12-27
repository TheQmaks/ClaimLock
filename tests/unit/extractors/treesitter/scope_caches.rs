use std::fmt::Write as _;

use super::{OversizedShared, SubtreeCaches, compute_oversized_shared};
use crate::errors::ClaimLockError;
use crate::extractors::languages::{LanguageId, build_cached_symbol_index, parse_source};
use crate::extractors::treesitter::{ParsedSource, extract_compact_from_tree_cached};
use crate::models::{IssueKind, SliceKind};

#[test]
fn subtree_caches_initialize_empty() {
    let caches = SubtreeCaches::default();
    let oversized = OversizedShared::default();
    assert!(caches.js_enum_members.is_empty());
    assert!(caches.js_type_params.is_empty());
    assert!(caches.py_class_timelines.is_empty());
    assert!(oversized.slices.is_empty());
    assert!(oversized.nodes.is_empty());
}

fn join_indexed(prefix: &str, count: usize) -> String {
    (0..count)
        .map(|i| format!("{prefix}{i}"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn assert_fanout_err(err: &ClaimLockError) {
    assert!(
        matches!(
            err,
            ClaimLockError::TargetResolution {
                kind: IssueKind::Broken,
                detail,
                ..
            } if detail.contains("fanout budget")
        ),
        "expected fanout budget error, got: {err:?}"
    );
}

#[test]
fn test_go_multiname_const_continuation_fanout_fails_closed_without_false_positives() {
    // Arrange (Pass 40 #7): 500 multi-name Go const continuations inheriting a ~150 KiB type
    // or preceding directive slice (> 64 MiB fanout) share one continuation `const_spec` primary
    // node but produce 500 distinct `TreeMemoKey::Symbol` entries via `inherited_value_node_id`.
    let a_names = join_indexed("A", 500);
    let a_vals = join_indexed("", 500);
    let b_names = join_indexed("B", 500);
    let big_type = format!("struct {{ {} int }}", "f".repeat(150_000));
    let big_type_src =
        format!("package p\nconst (\n    {a_names} {big_type} = {a_vals}\n    {b_names}\n)\n");
    let big_type_parsed = ParsedSource::new(
        LanguageId::Go,
        big_type_src.clone(),
        parse_source(LanguageId::Go, &big_type_src).unwrap(),
    );

    let big_dir = format!("//go:linkname x {}\n", "p".repeat(150_000));
    let big_prefix_src =
        format!("package p\nconst (\n    {a_names} = {a_vals}\n{big_dir}    {b_names}\n)\n");
    let big_prefix_parsed = ParsedSource::new(
        LanguageId::Go,
        big_prefix_src.clone(),
        parse_source(LanguageId::Go, &big_prefix_src).unwrap(),
    );

    let mut non_cont_src = String::from("package p\n");
    writeln!(non_cont_src, "//go:linkname x {}", "p".repeat(150_000)).unwrap();
    writeln!(non_cont_src, "const {a_names} = {a_vals}").unwrap();
    let non_cont_tree = parse_source(LanguageId::Go, &non_cont_src).unwrap();
    let non_cont_idx = build_cached_symbol_index(
        LanguageId::Go,
        non_cont_tree.root_node(),
        non_cont_src.as_bytes(),
    );
    let non_cont_oversized = compute_oversized_shared(&non_cont_idx, 1024 * 1024);

    // Act
    let b0_body_err = extract_compact_from_tree_cached(
        &big_type_parsed,
        Some("B0"),
        SliceKind::Body,
        "fanout.go#B0",
    )
    .unwrap_err();
    let b0_sig_err = extract_compact_from_tree_cached(
        &big_type_parsed,
        Some("B0"),
        SliceKind::Signature,
        "fanout.go#B0",
    )
    .unwrap_err();
    let b0_exists = extract_compact_from_tree_cached(
        &big_type_parsed,
        Some("B0"),
        SliceKind::Exists,
        "fanout.go#B0",
    )
    .unwrap();
    let prefix_err = extract_compact_from_tree_cached(
        &big_prefix_parsed,
        Some("B0"),
        SliceKind::Body,
        "prefix.go#B0",
    )
    .unwrap_err();

    // Assert
    assert_fanout_err(&b0_body_err);
    assert_fanout_err(&b0_sig_err);
    assert_fanout_err(&prefix_err);
    assert!(b0_exists.sig.starts_with("sha256:"));
    assert!(non_cont_oversized.slices.is_empty());
    assert!(non_cont_oversized.nodes.is_empty());
}
