use std::borrow::Cow;

use similar::{DiffOp, TextDiff};

use crate::extractors::{MAX_SNAPSHOT_BYTES, MAX_SNAPSHOT_LINES, truncate_snapshot};
use crate::models::Binding;

use super::snapshot::CachedEvidence;

// Truncated diff messages hardcode snapshot truncation limits from extractors/mod.rs.
// claimlock: src/extractors/mod.rs#MAX_SNAPSHOT_LINES (value)
// claimlock: src/extractors/mod.rs#MAX_SNAPSHOT_BYTES (value)
pub(super) const TRUNCATED_DIFF_FOOTER: &str =
    "... (snapshot truncated at 40 lines / 2048 bytes; changes beyond boundary not shown)\n";
pub(super) const TRUNCATED_DIFF_FALLBACK: &str = "(change occurred beyond the 40-line / 2048-byte snapshot limit; inspect target file directly)\n";

fn compute_snapshot_diff(old: Option<&str>, new: Option<&str>, target: &str) -> String {
    let old_buf = ensure_trailing_newline(old.unwrap_or(""));
    let new_buf = ensure_trailing_newline(new.unwrap_or(""));
    let diff = TextDiff::from_lines(&old_buf, &new_buf);
    render_unified_diff(&diff, target)
}

fn bound_diff_snapshot(raw: Option<&str>, already_truncated: bool) -> (Cow<'_, str>, bool) {
    let text = raw.unwrap_or("");
    if text.len() <= MAX_SNAPSHOT_BYTES
        && memchr::memchr_iter(b'\n', text.as_bytes())
            .nth(MAX_SNAPSHOT_LINES)
            .is_none()
    {
        return (Cow::Borrowed(text), already_truncated);
    }
    let (bounded, was_truncated) = truncate_snapshot(text, MAX_SNAPSHOT_LINES, MAX_SNAPSHOT_BYTES);
    (Cow::Owned(bounded), already_truncated || was_truncated)
}

pub(super) fn compute_stale_diff(
    locked: &Binding,
    current: &CachedEvidence,
    target: &str,
) -> String {
    let (old_raw, old_truncated) =
        bound_diff_snapshot(locked.snapshot.as_deref(), locked.snapshot_truncated);
    let (new_raw, new_truncated) =
        bound_diff_snapshot(current.snapshot.as_deref(), current.snapshot_truncated);
    if !old_truncated && !new_truncated {
        let diff = compute_snapshot_diff(Some(old_raw.as_ref()), Some(new_raw.as_ref()), target);
        return if diff.trim().is_empty() {
            "(snapshot text unchanged; canonical evidence signature changed)\n".to_owned()
        } else {
            diff
        };
    }

    let old_buf = ensure_trailing_newline(old_raw.as_ref());
    let new_buf = ensure_trailing_newline(new_raw.as_ref());
    let initial = TextDiff::from_lines(&old_buf, &new_buf);
    let (old_keep, new_keep) = truncated_diff_keep_counts(
        &initial,
        old_truncated,
        new_truncated,
        old_raw.len(),
        new_raw.len(),
    );

    let mut rendered = if old_keep < initial.old_len() || new_keep < initial.new_len() {
        let trimmed_old = prefix_lines_str(
            &old_buf,
            initial.iter_old_slices(),
            old_keep,
            initial.old_len(),
        );
        let trimmed_new = prefix_lines_str(
            &new_buf,
            initial.iter_new_slices(),
            new_keep,
            initial.new_len(),
        );
        let trimmed_diff = TextDiff::from_lines(trimmed_old, trimmed_new);
        render_unified_diff(&trimmed_diff, target)
    } else {
        render_unified_diff(&initial, target)
    };

    if rendered.trim().is_empty() {
        return TRUNCATED_DIFF_FALLBACK.to_owned();
    }
    if !rendered.ends_with('\n') {
        rendered.push('\n');
    }
    rendered.push_str(TRUNCATED_DIFF_FOOTER);
    rendered
}

fn render_unified_diff(diff: &TextDiff<'_, '_, str>, target: &str) -> String {
    let old_header = format!("a/{target} (locked)");
    let new_header = format!("b/{target} (current)");
    diff.unified_diff()
        .context_radius(3)
        .header(&old_header, &new_header)
        .to_string()
}

fn is_strict_nonempty_line_prefix(a: &str, b: &str) -> bool {
    let a = a.trim_end_matches(['\r', '\n']);
    let b = b.trim_end_matches(['\r', '\n']);
    !a.is_empty() && !b.is_empty() && a != b && (a.starts_with(b) || b.starts_with(a))
}

fn prefix_lines_str<'a, 'b>(
    buf: &'a str,
    slices: impl Iterator<Item = &'b str>,
    keep: usize,
    total: usize,
) -> &'a str {
    if keep >= total {
        return buf;
    }
    let byte_len: usize = slices.take(keep).map(str::len).sum();
    &buf[..byte_len]
}

fn slices_match(
    diff: &TextDiff<'_, '_, str>,
    old_start: usize,
    new_start: usize,
    len: usize,
) -> bool {
    (0..len).all(|k| diff.old_slice(old_start + k) == diff.new_slice(new_start + k))
}

fn slid_boundary_keep_counts(
    diff: &TextDiff<'_, '_, str>,
    ops: &[DiffOp],
    last_eq_idx: usize,
    old_truncated: bool,
    new_truncated: bool,
) -> (usize, usize) {
    let old_len = diff.old_len();
    let new_len = diff.new_len();
    // Common-suffix trimming + indent heuristic can slide a boundary Delete/Insert
    // just before a matching trailing Equal (e.g. repeated closing `}` lines).
    if let Some(DiffOp::Equal {
        old_index: e_old,
        new_index: e_new,
        len: e_len,
    }) = ops.get(last_eq_idx).copied()
        && last_eq_idx >= 2
        && ops[..last_eq_idx - 1]
            .iter()
            .any(|op| !matches!(op, DiffOp::Equal { .. }))
    {
        match ops[last_eq_idx - 1] {
            DiffOp::Delete {
                old_index: d_start,
                old_len: d_len,
                ..
            } if new_truncated && slices_match(diff, d_start, e_new, e_len) => {
                return (old_len.saturating_sub(d_len), new_len);
            }
            DiffOp::Insert {
                new_index: i_start,
                new_len: i_len,
                ..
            } if old_truncated && slices_match(diff, e_old, i_start, e_len) => {
                return (old_len, new_len.saturating_sub(i_len));
            }
            _ => {}
        }
    }
    (old_len, new_len)
}

fn byte_cut_prefix_keep_counts(
    diff: &TextDiff<'_, '_, str>,
    tail_ops: &[DiffOp],
    old_raw_bytes: usize,
    new_raw_bytes: usize,
) -> Option<(usize, usize)> {
    let [
        DiffOp::Replace {
            old_index,
            old_len: 1,
            new_index,
            new_len: 1,
        },
    ] = *tail_ops
    else {
        return None;
    };
    if old_index + 1 != diff.old_len() || new_index + 1 != diff.new_len() {
        return None;
    }
    let (Some(old_line), Some(new_line)) = (diff.old_slice(old_index), diff.new_slice(new_index))
    else {
        return None;
    };
    if !is_strict_nonempty_line_prefix(old_line, new_line) {
        return None;
    }
    // Only suppress a strict-prefix tail replacement when the snapshot holding the
    // shorter prefix actually hit the byte-truncation boundary (allowing up to 3 bytes
    // for a UTF-8 char boundary); otherwise it may be a real edit on a line-truncated tail.
    let old_trimmed = old_line.trim_end_matches(['\r', '\n']);
    let new_trimmed = new_line.trim_end_matches(['\r', '\n']);
    let shorter_bytes = if old_trimmed.len() < new_trimmed.len() {
        old_raw_bytes
    } else {
        new_raw_bytes
    };
    (shorter_bytes >= MAX_SNAPSHOT_BYTES.saturating_sub(3)).then_some((old_index, new_index))
}

fn truncated_diff_keep_counts(
    diff: &TextDiff<'_, '_, str>,
    old_truncated: bool,
    new_truncated: bool,
    old_raw_bytes: usize,
    new_raw_bytes: usize,
) -> (usize, usize) {
    let old_len = diff.old_len();
    let new_len = diff.new_len();
    let ops = diff.ops();

    let Some(last_eq_idx) = ops
        .iter()
        .rposition(|op| matches!(op, DiffOp::Equal { .. }))
    else {
        return (old_len, new_len);
    };
    let has_earlier_edit = ops[..last_eq_idx]
        .iter()
        .any(|op| !matches!(op, DiffOp::Equal { .. }));
    if !has_earlier_edit {
        return (old_len, new_len);
    }

    let tail_ops = &ops[last_eq_idx + 1..];
    if tail_ops.is_empty() {
        return slid_boundary_keep_counts(diff, ops, last_eq_idx, old_truncated, new_truncated);
    }

    if new_truncated
        && tail_ops
            .iter()
            .all(|op| matches!(op, DiffOp::Delete { .. }))
    {
        return (tail_ops[0].old_range().start, new_len);
    }
    if old_truncated
        && tail_ops
            .iter()
            .all(|op| matches!(op, DiffOp::Insert { .. }))
    {
        return (old_len, tail_ops[0].new_range().start);
    }
    if old_truncated
        && new_truncated
        && let Some(counts) =
            byte_cut_prefix_keep_counts(diff, tail_ops, old_raw_bytes, new_raw_bytes)
    {
        return counts;
    }

    (old_len, new_len)
}

fn ensure_trailing_newline(text: &str) -> String {
    if text.is_empty() || text.ends_with('\n') {
        text.to_owned()
    } else {
        format!("{text}\n")
    }
}

#[cfg(test)]
#[path = "../../tests/unit/engine/diff.rs"]
mod tests;
