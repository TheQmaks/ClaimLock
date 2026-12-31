use std::collections::HashSet;

use tempfile::TempDir;

use super::*;
use crate::engine::CheckOptions;
use crate::engine::scope::normalize_scope_paths;
use crate::models::{BindingStatus, Config};
use crate::test_support::write_file;

fn make_issue(
    source: &str,
    line: Option<usize>,
    target: &str,
    slice: Option<SliceKind>,
    id: &str,
    kind: IssueKind,
) -> CheckIssue {
    CheckIssue {
        kind,
        source: source.to_owned(),
        line,
        target: target.to_owned(),
        slice,
        claim_text: String::new(),
        detail: "detail".to_owned(),
        diff: None,
        id: id.to_owned(),
    }
}

fn make_status_entry(
    source: &str,
    line: Option<usize>,
    target: &str,
    slice: Option<SliceKind>,
    id: &str,
    status: BindingStatus,
) -> StatusEntry {
    StatusEntry {
        source: source.to_owned(),
        line,
        target: target.to_owned(),
        slice,
        status,
        claim_text: String::new(),
        id: id.to_owned(),
    }
}

fn make_binding(source: &str, target: &str, slice: SliceKind, id: &str) -> Binding {
    Binding {
        source: source.to_owned(),
        target: target.to_owned(),
        slice,
        sig: "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_owned(),
        snapshot: Some("val".to_owned()),
        snapshot_truncated: false,
        id: id.to_owned(),
    }
}

#[test]
fn test_sort_issues_orders_by_source_line_target_slice_id_and_kind() {
    // Arrange: each adjacent pair tests one tie-breaker beating all later keys
    let expected = vec![
        make_issue(
            "a.md",
            None,
            "src/z.rs",
            Some(SliceKind::Value),
            "z",
            IssueKind::UnsupportedSlice,
        ),
        make_issue(
            "a.md",
            Some(2),
            "src/a.rs",
            None,
            "z",
            IssueKind::UnsupportedSlice,
        ),
        make_issue(
            "a.md",
            Some(2),
            "src/a.rs",
            Some(SliceKind::Body),
            "",
            IssueKind::Stale,
        ),
        make_issue(
            "a.md",
            Some(2),
            "src/a.rs",
            Some(SliceKind::Body),
            "",
            IssueKind::Broken,
        ),
        make_issue(
            "a.md",
            Some(2),
            "src/a.rs",
            Some(SliceKind::Body),
            "alt",
            IssueKind::Stale,
        ),
        make_issue(
            "a.md",
            Some(2),
            "src/a.rs",
            Some(SliceKind::Value),
            "",
            IssueKind::Stale,
        ),
        make_issue("a.md", Some(2), "src/b.rs", None, "", IssueKind::Stale),
        make_issue("a.md", Some(10), "src/a.rs", None, "", IssueKind::Stale),
        make_issue("b.md", None, "src/a.rs", None, "", IssueKind::Stale),
    ];
    let mut actual = vec![
        expected[8].clone(),
        expected[4].clone(),
        expected[0].clone(),
        expected[7].clone(),
        expected[2].clone(),
        expected[6].clone(),
        expected[1].clone(),
        expected[5].clone(),
        expected[3].clone(),
    ];

    // Act
    sort_issues(&mut actual);

    // Assert
    assert_eq!(actual, expected);
}

#[test]
fn test_sort_status_entries_orders_by_source_line_target_slice_id_and_status() {
    // Arrange: each adjacent pair tests one tie-breaker beating all later keys
    let expected = vec![
        make_status_entry(
            "a.md",
            None,
            "src/z.rs",
            Some(SliceKind::Value),
            "z",
            BindingStatus::Orphan,
        ),
        make_status_entry(
            "a.md",
            Some(3),
            "src/a.rs",
            None,
            "z",
            BindingStatus::Orphan,
        ),
        make_status_entry(
            "a.md",
            Some(3),
            "src/a.rs",
            Some(SliceKind::Body),
            "",
            BindingStatus::Ok,
        ),
        make_status_entry(
            "a.md",
            Some(3),
            "src/a.rs",
            Some(SliceKind::Body),
            "",
            BindingStatus::Stale,
        ),
        make_status_entry(
            "a.md",
            Some(3),
            "src/a.rs",
            Some(SliceKind::Body),
            "alt",
            BindingStatus::Ok,
        ),
        make_status_entry(
            "a.md",
            Some(3),
            "src/a.rs",
            Some(SliceKind::Value),
            "",
            BindingStatus::Ok,
        ),
        make_status_entry("a.md", Some(3), "src/b.rs", None, "", BindingStatus::Ok),
        make_status_entry("a.md", Some(12), "src/a.rs", None, "", BindingStatus::Ok),
        make_status_entry("b.md", None, "src/a.rs", None, "", BindingStatus::Ok),
    ];
    let mut actual = vec![
        expected[7].clone(),
        expected[3].clone(),
        expected[8].clone(),
        expected[1].clone(),
        expected[5].clone(),
        expected[0].clone(),
        expected[6].clone(),
        expected[2].clone(),
        expected[4].clone(),
    ];

    // Act
    sort_status_entries(&mut actual);

    // Assert
    assert_eq!(actual, expected);
}

#[test]
fn test_binding_from_evidence_clears_snapshot_on_exists_and_preserves_other_slices() {
    // Arrange
    let ev = CachedEvidence {
        sig: "sha256:1234567890abcdef".to_owned(),
        snapshot: Some("fn run() {}".to_owned()),
        snapshot_truncated: true,
    };
    let exists_dir = Directive {
        source: "README.md".to_owned(),
        line: 5,
        target_path: "Dockerfile".to_owned(),
        resolved_target_path: None,
        symlink_hops: Vec::new(),
        selector: None,
        slice: SliceKind::Exists,
        id: "docker".to_owned(),
        claim_text: "Has Dockerfile.".to_owned(),
        raw_target: "Dockerfile".to_owned(),
    };
    let body_dir = Directive {
        source: "docs/spec.md".to_owned(),
        line: 9,
        target_path: "src/app.rs".to_owned(),
        resolved_target_path: None,
        symlink_hops: Vec::new(),
        selector: Some("run".to_owned()),
        slice: SliceKind::Body,
        id: "primary".to_owned(),
        claim_text: "Runs app.".to_owned(),
        raw_target: "src/app.rs#run".to_owned(),
    };
    let expected_exists = Binding {
        source: "README.md".to_owned(),
        target: "Dockerfile".to_owned(),
        slice: SliceKind::Exists,
        sig: "sha256:1234567890abcdef".to_owned(),
        snapshot: None,
        snapshot_truncated: false,
        id: "docker".to_owned(),
    };
    let expected_body = Binding {
        source: "docs/spec.md".to_owned(),
        target: "src/app.rs#run".to_owned(),
        slice: SliceKind::Body,
        sig: "sha256:1234567890abcdef".to_owned(),
        snapshot: Some("fn run() {}".to_owned()),
        snapshot_truncated: true,
        id: "primary".to_owned(),
    };

    // Act
    let actual_exists = binding_from_evidence(&exists_dir, &ev);
    let actual_exists_by_key = binding_from_evidence_with_key(&exists_dir.key(), &ev);
    let actual_body = binding_from_evidence(&body_dir, &ev);
    let actual_body_by_key = binding_from_evidence_with_key(&body_dir.key(), &ev);

    // Assert
    assert_eq!(actual_exists, expected_exists);
    assert_eq!(actual_exists_by_key, expected_exists);
    assert_eq!(actual_body, expected_body);
    assert_eq!(actual_body_by_key, expected_body);
}

#[test]
fn test_collect_oversized_source_errors_with_and_without_target_filter() {
    // Arrange
    let dir = TempDir::new().unwrap();
    write_file(dir.path(), "docs/huge.md", &"x".repeat(64));
    write_file(dir.path(), "docs/small.md", "short\n");
    let mut cfg = Config::default();
    cfg.scan.max_file_bytes = 32;

    let b_a = make_binding("docs/huge.md", "src/a.py#X", SliceKind::Value, "a");
    let b_b = make_binding("docs/huge.md", "src/b.py#Y", SliceKind::Signature, "");
    let b_live = make_binding("docs/huge.md", "src/live.py#Z", SliceKind::Exists, "");
    let b_small = make_binding("docs/small.md", "src/a.py#X", SliceKind::Value, "");

    let mut lockfile = Lockfile::default();
    for b in [&b_a, &b_b, &b_live, &b_small] {
        lockfile.insert_binding(b.key(), b.clone());
    }
    let snap = RepoSnapshot::load_with_loaded_meta(
        dir.path(),
        cfg,
        lockfile,
        crate::config::RepoMounts::default(),
        None,
    )
    .unwrap();
    let live_keys = HashSet::from([b_live.key()]);
    let expected_detail = "source file exceeds scan.max_file_bytes (32 bytes); increase limit in .claimlock.toml or exclude it";
    let expected_a = CheckIssue {
        kind: IssueKind::Broken,
        source: "docs/huge.md".to_owned(),
        line: None,
        target: "src/a.py#X".to_owned(),
        slice: Some(SliceKind::Value),
        claim_text: String::new(),
        detail: expected_detail.to_owned(),
        diff: None,
        id: "a".to_owned(),
    };
    let expected_b = CheckIssue {
        kind: IssueKind::Broken,
        source: "docs/huge.md".to_owned(),
        line: None,
        target: "src/b.py#Y".to_owned(),
        slice: Some(SliceKind::Signature),
        claim_text: String::new(),
        detail: expected_detail.to_owned(),
        diff: None,
        id: String::new(),
    };
    let other_scope =
        normalize_scope_paths(dir.path(), dir.path(), &["docs/small.md".to_owned()]).unwrap();

    // Act
    let mut unfiltered = Vec::new();
    collect_oversized_source_errors(&snap, &live_keys, None, None, &mut unfiltered);
    let mut filtered = Vec::new();
    let target_b = TargetFilter::exact("src/b.py#Y");
    collect_oversized_source_errors(&snap, &live_keys, None, Some(&target_b), &mut filtered);
    let mut out_of_scope = Vec::new();
    collect_oversized_source_errors(
        &snap,
        &live_keys,
        other_scope.as_ref(),
        None,
        &mut out_of_scope,
    );

    // Assert
    assert_eq!(unfiltered, vec![expected_a, expected_b.clone()]);
    assert_eq!(filtered, vec![expected_b]);
    assert_eq!(out_of_scope, Vec::new());
}

#[test]
fn test_collect_missing_lockfile_issues_distinguishes_orphan_oversized_and_scope() {
    // Arrange
    let dir = TempDir::new().unwrap();
    write_file(dir.path(), "docs/huge.md", &"x".repeat(64));
    write_file(dir.path(), "docs/ok.md", "No directives.\n");
    write_file(dir.path(), "docs/other.md", "No directives.\n");
    write_file(dir.path(), "src/target.py", "X = 1\n");
    let mut cfg = Config::default();
    cfg.scan.max_file_bytes = 32;

    let b_live = make_binding("docs/ok.md", "src/target.py#LIVE", SliceKind::Value, "");
    let b_orphan = make_binding("docs/ok.md", "src/target.py#X", SliceKind::Value, "orp");
    let b_oversized = make_binding("docs/huge.md", "src/target.py#Y", SliceKind::Body, "");
    let b_outside = make_binding("docs/other.md", "src/other.py#Z", SliceKind::Value, "");

    let mut lockfile = Lockfile::default();
    for b in [&b_live, &b_orphan, &b_oversized, &b_outside] {
        lockfile.insert_binding(b.key(), b.clone());
    }
    let snap = RepoSnapshot::load_with_loaded_meta(
        dir.path(),
        cfg,
        lockfile,
        crate::config::RepoMounts::default(),
        None,
    )
    .unwrap();
    let live_keys = HashSet::from([b_live.key()]);
    let scope = CheckScope::build(
        dir.path(),
        dir.path(),
        &crate::config::RepoMounts::default(),
        &CheckOptions {
            paths: vec!["src/target.py".to_owned()],
            ..CheckOptions::default()
        },
    )
    .unwrap();
    let expected = vec![
        CheckIssue {
            kind: IssueKind::Broken,
            source: "docs/huge.md".to_owned(),
            line: None,
            target: "src/target.py#Y".to_owned(),
            slice: Some(SliceKind::Body),
            claim_text: String::new(),
            detail: "source file exceeds scan.max_file_bytes (32 bytes); increase limit in .claimlock.toml or exclude it".to_owned(),
            diff: None,
            id: String::new(),
        },
        CheckIssue {
            kind: IssueKind::Orphan,
            source: "docs/ok.md".to_owned(),
            line: None,
            target: "src/target.py#X".to_owned(),
            slice: Some(SliceKind::Value),
            claim_text: String::new(),
            detail: "lockfile binding has no matching directive in repository (run `claimlock lock` to prune)".to_owned(),
            diff: None,
            id: "orp".to_owned(),
        },
    ];

    // Act
    let mut issues = Vec::new();
    collect_missing_lockfile_issues(&snap, &scope, &live_keys, &mut issues);

    // Assert
    assert_eq!(issues, expected);
}

#[test]
fn test_directive_error_to_issue_preserves_optional_slice_and_id() {
    // Arrange
    let dup_err = DirectiveErrorItem {
        source: "docs/a.md".to_owned(),
        line: 8,
        kind: IssueKind::DuplicateBinding,
        raw_target: "src/app.rs#run".to_owned(),
        target_path: Some("src/app.rs".to_owned()),
        resolved_target_path: None,
        symlink_hops: Vec::new(),
        slice: Some(SliceKind::Signature),
        id: "foo".to_owned(),
        detail: "duplicate binding in same file with id=foo (first seen at line 3); use a distinct id=<slug>".to_owned(),
        claim_text: "Runs app.".to_owned(),
    };
    let expected = CheckIssue {
        kind: IssueKind::DuplicateBinding,
        source: "docs/a.md".to_owned(),
        line: Some(8),
        target: "src/app.rs#run".to_owned(),
        slice: Some(SliceKind::Signature),
        claim_text: "Runs app.".to_owned(),
        detail: "duplicate binding in same file with id=foo (first seen at line 3); use a distinct id=<slug>".to_owned(),
        diff: None,
        id: "foo".to_owned(),
    };

    // Act
    let actual = directive_error_to_issue(&dup_err);

    // Assert
    assert_eq!(actual, expected);
}
