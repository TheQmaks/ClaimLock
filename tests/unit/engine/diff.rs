use std::ops::RangeInclusive;

use super::*;
use crate::models::SliceKind;

fn make_stale_pair(
    old_snap: &str,
    old_truncated: bool,
    new_snap: &str,
    new_truncated: bool,
) -> (Binding, CachedEvidence) {
    let locked = Binding {
        source: "docs/spec.md".to_owned(),
        target: "src/big.rs#run".to_owned(),
        slice: SliceKind::Body,
        sig: "sha256:old".to_owned(),
        snapshot: Some(old_snap.to_owned()),
        snapshot_truncated: old_truncated,
        id: String::new(),
    };
    let current = CachedEvidence {
        sig: "sha256:new".to_owned(),
        snapshot: Some(new_snap.to_owned()),
        snapshot_truncated: new_truncated,
    };
    (locked, current)
}

fn numbered_lines(range: RangeInclusive<usize>) -> Vec<String> {
    range.map(|n| format!("    let v{n} = {n};")).collect()
}

#[test]
fn test_truncated_stale_diff_early_insert_suppresses_phantom_trailing_delete() {
    // Arrange: 40-line truncated snapshot where inserting 2 lines early shifts lines 39-40 off
    let old_lines = numbered_lines(1..=40);
    let mut new_lines = numbered_lines(1..=4);
    new_lines.push("    let inserted_a = 100;".to_owned());
    new_lines.push("    let inserted_b = 200;".to_owned());
    new_lines.extend(numbered_lines(5..=38));
    let (locked, current) =
        make_stale_pair(&old_lines.join("\n"), true, &new_lines.join("\n"), true);

    // Act
    let diff = compute_stale_diff(&locked, &current, "src/big.rs#run");

    // Assert
    assert!(diff.contains("+    let inserted_a = 100;\n"));
    assert!(diff.contains("+    let inserted_b = 200;\n"));
    assert!(!diff.contains("-    let v39 = 39;"));
    assert!(!diff.contains("-    let v40 = 40;"));
    assert!(diff.ends_with(TRUNCATED_DIFF_FOOTER));

    // Repeated trailing closing braces (`}` on lines 39-40) also suppress phantom `-    }`
    let mut braced_old = numbered_lines(1..=38);
    braced_old.push("    }".to_owned());
    braced_old.push("    }".to_owned());
    let mut braced_new = numbered_lines(1..=4);
    braced_new.push("    let inserted = 1;".to_owned());
    braced_new.extend(numbered_lines(5..=38));
    braced_new.push("    }".to_owned());
    let (b_locked, b_current) =
        make_stale_pair(&braced_old.join("\n"), true, &braced_new.join("\n"), true);
    let braced_diff = compute_stale_diff(&b_locked, &b_current, "src/big.rs#run");
    assert!(braced_diff.contains("+    let inserted = 1;\n"));
    assert!(!braced_diff.contains("-    }"));
    assert!(braced_diff.ends_with(TRUNCATED_DIFF_FOOTER));
}

#[test]
fn test_truncated_stale_diff_early_delete_suppresses_phantom_trailing_insert() {
    // Arrange: 40-line truncated snapshot where deleting line 5 pulls line 41 into current
    let old_lines = numbered_lines(1..=40);
    let mut new_lines = numbered_lines(1..=4);
    new_lines.extend(numbered_lines(6..=41));
    let (locked, current) =
        make_stale_pair(&old_lines.join("\n"), true, &new_lines.join("\n"), true);

    // Act
    let diff = compute_stale_diff(&locked, &current, "src/big.rs#run");

    // Assert
    assert!(diff.contains("-    let v5 = 5;\n"));
    assert!(!diff.contains("+    let v41 = 41;"));
    assert!(diff.ends_with(TRUNCATED_DIFF_FOOTER));
}

#[test]
fn test_truncated_stale_diff_mid_line_byte_cut_prefix_artifact_suppressed() {
    // Arrange: both snapshots byte-truncated mid-line at MAX_SNAPSHOT_BYTES after an edit on line 3
    let pad = "x".repeat(86);
    let mut old_lines: Vec<String> = (1..=19)
        .map(|i| format!("    let v{i} = {i}; // {pad}"))
        .collect();
    let mut new_lines = old_lines.clone();
    new_lines[2] = format!("    let v3 = 333_333; // {pad}");
    let old_prefix_len: usize = old_lines.iter().map(|l| l.len() + 1).sum();
    let tail_space = MAX_SNAPSHOT_BYTES.saturating_sub(old_prefix_len);
    let full_tail =
        "    let total = compute_invoice(order, discount, tax, shipping, currency, metadata);";
    old_lines.push(full_tail[..tail_space.min(full_tail.len())].to_owned());
    let new_prefix_len: usize = new_lines.iter().map(|l| l.len() + 1).sum();
    let new_tail_space = MAX_SNAPSHOT_BYTES.saturating_sub(new_prefix_len);
    new_lines.push(full_tail[..new_tail_space.min(full_tail.len())].to_owned());
    let old_snap = old_lines.join("\n");
    let new_snap = new_lines.join("\n");
    assert_eq!(new_snap.len(), MAX_SNAPSHOT_BYTES);
    let (locked, current) = make_stale_pair(&old_snap, true, &new_snap, true);

    // Act
    let diff = compute_stale_diff(&locked, &current, "src/big.rs#run");

    // Assert
    assert!(diff.contains(&format!("-    let v3 = 3; // {pad}\n")));
    assert!(diff.contains(&format!("+    let v3 = 333_333; // {pad}\n")));
    assert!(!diff.contains("compute_invoice"));
    assert!(diff.ends_with(TRUNCATED_DIFF_FOOTER));
}

#[test]
fn test_truncated_stale_diff_preserves_line_40_prefix_edit_under_byte_cap() {
    // Arrange: 40-line (<MAX_SNAPSHOT_BYTES) snapshots where BOTH line 3 AND line 40
    // (prefix-shaped: `timeout = 10` -> `timeout = 100`) are edited
    let mut old_lines = numbered_lines(1..=39);
    old_lines.push("    let timeout = 10".to_owned());
    let mut new_lines = numbered_lines(1..=39);
    new_lines[2] = "    let v3 = 300;".to_owned();
    new_lines.push("    let timeout = 100".to_owned());
    let old_snap = old_lines.join("\n");
    let new_snap = new_lines.join("\n");
    assert!(old_snap.len() < MAX_SNAPSHOT_BYTES - 3);
    let (locked, current) = make_stale_pair(&old_snap, true, &new_snap, true);

    // Act
    let diff = compute_stale_diff(&locked, &current, "src/big.rs#run");

    // Assert
    assert!(diff.contains("-    let v3 = 3;\n"));
    assert!(diff.contains("+    let v3 = 300;\n"));
    assert!(diff.contains("-    let timeout = 10\n"));
    assert!(diff.contains("+    let timeout = 100\n"));
    assert!(diff.ends_with(TRUNCATED_DIFF_FOOTER));
}

#[test]
fn test_truncated_stale_diff_edit_only_on_line_40_is_preserved() {
    // Arrange: edit ONLY on line 40 (including a strict-prefix edit) must NOT be stripped
    let old_lines = numbered_lines(1..=40);
    let mut new_lines_changed = numbered_lines(1..=40);
    new_lines_changed[39] = "    let v40 = 999;".to_owned();
    let mut new_lines_prefix = numbered_lines(1..=40);
    new_lines_prefix[39] = "    let v40 = 4".to_owned();

    let (locked_a, current_a) = make_stale_pair(
        &old_lines.join("\n"),
        true,
        &new_lines_changed.join("\n"),
        true,
    );
    let (locked_b, current_b) = make_stale_pair(
        &old_lines.join("\n"),
        true,
        &new_lines_prefix.join("\n"),
        true,
    );

    // Act
    let diff_changed = compute_stale_diff(&locked_a, &current_a, "src/big.rs#run");
    let diff_prefix = compute_stale_diff(&locked_b, &current_b, "src/big.rs#run");

    // Assert
    assert!(diff_changed.contains("-    let v40 = 40;\n"));
    assert!(diff_changed.contains("+    let v40 = 999;\n"));
    assert!(diff_changed.ends_with(TRUNCATED_DIFF_FOOTER));

    assert!(diff_prefix.contains("-    let v40 = 40;\n"));
    assert!(diff_prefix.contains("+    let v40 = 4\n"));
    assert!(diff_prefix.ends_with(TRUNCATED_DIFF_FOOTER));
}

#[test]
fn test_truncated_stale_diff_edit_beyond_limit_uses_fallback_message() {
    // Arrange: identical 40-line truncated snapshots (change occurred after line 40)
    let snap = numbered_lines(1..=40).join("\n");
    let (locked, current) = make_stale_pair(&snap, true, &snap, true);

    // Act
    let diff = compute_stale_diff(&locked, &current, "src/big.rs#run");

    // Assert
    assert_eq!(diff, TRUNCATED_DIFF_FALLBACK);
}

#[test]
fn test_non_truncated_stale_diff_unchanged_without_footer() {
    // Arrange: non-truncated snapshots with both an earlier insert and a real trailing delete
    let old_snap = "a\nb\nc\nd\ne\nf\ng\n";
    let new_snap = "a\ninserted\nb\nc\nd\ne\nf\n";
    let (locked, current) = make_stale_pair(old_snap, false, new_snap, false);
    let expected = compute_snapshot_diff(Some(old_snap), Some(new_snap), "src/big.rs#run");

    // Act
    let diff = compute_stale_diff(&locked, &current, "src/big.rs#run");

    // Assert
    assert_eq!(diff, expected);
    assert!(diff.contains("-g\n"));
    assert!(!diff.contains("snapshot truncated"));
}

#[test]
fn test_non_truncated_stale_diff_unchanged_text_falls_back_to_canonical_notice() {
    // Arrange: identical non-truncated snapshots (signature changed only in canonical form)
    let (locked, current) = make_stale_pair("const X = 1;\n", false, "const X = 1;\n", false);
    let expected = "(snapshot text unchanged; canonical evidence signature changed)\n";

    // Act
    let diff = compute_stale_diff(&locked, &current, "src/big.rs#run");

    // Assert
    assert_eq!(diff, expected);
}

#[test]
fn test_slid_boundary_keep_counts_trims_slid_insert_only_when_old_truncated_and_matching() {
    // Arrange: early Delete followed by a boundary Insert slid before a matching trailing Equal
    let old_buf = "a\nb\nc\n    }\n";
    let new_matching = "a\nc\n    }\n    }\n";
    let new_mismatch = "a\nc\n    x\n    }\n";
    let diff_matching = TextDiff::from_lines(old_buf, new_matching);
    let diff_mismatch = TextDiff::from_lines(old_buf, new_mismatch);
    let slid_ops = [
        DiffOp::Equal {
            old_index: 0,
            new_index: 0,
            len: 1,
        },
        DiffOp::Delete {
            old_index: 1,
            old_len: 1,
            new_index: 1,
        },
        DiffOp::Equal {
            old_index: 2,
            new_index: 1,
            len: 1,
        },
        DiffOp::Insert {
            old_index: 3,
            new_index: 2,
            new_len: 1,
        },
        DiffOp::Equal {
            old_index: 3,
            new_index: 3,
            len: 1,
        },
    ];

    // Act
    let keep_truncated = slid_boundary_keep_counts(&diff_matching, &slid_ops, 4, true, false);
    let keep_not_truncated = slid_boundary_keep_counts(&diff_matching, &slid_ops, 4, false, false);
    let keep_mismatch = slid_boundary_keep_counts(&diff_mismatch, &slid_ops, 4, true, false);

    // Assert
    assert_eq!(keep_truncated, (4, 3));
    assert_eq!(keep_not_truncated, (4, 4));
    assert_eq!(keep_mismatch, (4, 4));
}

#[test]
fn test_compute_stale_diff_defensively_bounds_oversized_snapshots_fast() {
    use std::time::{Duration, Instant};

    // Arrange: synthetic Binding bypassing load_lockfile with 200k newlines vs 40-line current
    let huge_old = "\n".repeat(200_000);
    let current_snap = numbered_lines(1..=40).join("\n");
    let (locked, current) = make_stale_pair(&huge_old, false, &current_snap, false);

    // Act
    let start = Instant::now();
    let diff = compute_stale_diff(&locked, &current, "src/big.rs#run");
    let elapsed = start.elapsed();

    // Assert: O(1) bounded diff with truncation footer instead of O(N^{3/2}) Myers hang
    assert!(diff.contains("+    let v1 = 1;\n"));
    assert!(diff.ends_with(TRUNCATED_DIFF_FOOTER));
    assert!(
        diff.len() < 8_192,
        "defensively bounded diff exceeded 8 KiB ({} bytes)",
        diff.len()
    );
    assert!(
        elapsed < Duration::from_millis(100),
        "oversized snapshot diff took too long: {elapsed:?}"
    );
}
