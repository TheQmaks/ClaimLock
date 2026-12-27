use std::borrow::Cow;
use std::io::Write;

use serde::Serialize;

use crate::engine::{CheckReport, ConfirmReport, InitAction, InitReport, LockReport, StatusReport};
use crate::errors::ClaimLockError;
use crate::lockfile::LOCKFILE_NAME;
use crate::models::{BindingStatus, CheckIssue, IssueKind, RefMatch};
use crate::templates::{GITHUB_ACTIONS_SNIPPET, PRE_COMMIT_SNIPPET};

pub(super) fn format_init_text<W: Write>(
    w: &mut W,
    report: &InitReport,
) -> Result<(), ClaimLockError> {
    for entry in &report.entries {
        let path = sanitize_terminal_text(&entry.path);
        match entry.action {
            InitAction::Created => writeln!(w, "created {path}")?,
            InitAction::Kept => writeln!(w, "kept existing {path}")?,
        }
    }
    writeln!(w)?;
    writeln!(w, "{PRE_COMMIT_SNIPPET}")?;
    writeln!(w, "{GITHUB_ACTIONS_SNIPPET}")?;
    Ok(())
}

pub(super) fn write_json<W: Write, T: Serialize>(w: &mut W, val: &T) -> Result<(), ClaimLockError> {
    let json = serde_json::to_string_pretty(val)
        .map_err(|err| ClaimLockError::Serialization(format!("failed to serialize JSON: {err}")))?;
    writeln!(w, "{json}")?;
    Ok(())
}

pub(super) fn format_check_text<W: Write>(
    w: &mut W,
    report: &CheckReport,
    use_color: bool,
) -> Result<(), ClaimLockError> {
    for issue in &report.issues {
        write_issue_block(w, issue, use_color)?;
    }

    if report.issues.is_empty() {
        writeln!(
            w,
            "{}",
            paint(
                &format!("claimlock: ok ({} binding(s) verified)", report.ok_count),
                "32",
                use_color
            )
        )?;
    } else {
        writeln!(
            w,
            "claimlock: checked {} binding(s), {} ok, {} issue(s)",
            report.checked_count,
            report.ok_count,
            report.issues.len()
        )?;
    }
    Ok(())
}

pub(super) fn format_lock_text<W1: Write, W2: Write>(
    stdout: &mut W1,
    stderr: &mut W2,
    report: &LockReport,
    dry_run: bool,
    use_color: bool,
) -> Result<(), ClaimLockError> {
    if !report.errors.is_empty() {
        return write_atomic_abort_errors(stderr, "lock", &report.errors, use_color);
    }

    if !report.untouched_stale.is_empty() {
        writeln!(
            stderr,
            "warning: left {} STALE binding(s) untouched (inspect diffs and run `claimlock confirm`):",
            report.untouched_stale.len()
        )?;
        for stale in &report.untouched_stale {
            let loc_buf = format_loc(&stale.source, stale.line);
            let loc = sanitize_terminal_text(&loc_buf);
            let target = sanitize_terminal_text(&stale.target);
            let id_part = format_id_suffix(&stale.id);
            writeln!(stderr, "  [STALE] {loc} -> {target}{id_part}")?;
        }
    }

    let verb = if dry_run { "would update" } else { "locked" };
    writeln!(
        stdout,
        "claimlock lock: {verb} (+{} added, -{} pruned, {} stale untouched)",
        report.added.len(),
        report.pruned.len(),
        report.untouched_stale.len()
    )?;
    for key in &report.added {
        let id_part = format_id_suffix(&key.id);
        writeln!(
            stdout,
            "  + {} -> {} ({}){id_part}",
            sanitize_terminal_text(&key.source),
            sanitize_terminal_text(&key.target),
            key.slice
        )?;
    }
    for key in &report.pruned {
        let id_part = format_id_suffix(&key.id);
        writeln!(
            stdout,
            "  - {} -> {} ({}){id_part}",
            sanitize_terminal_text(&key.source),
            sanitize_terminal_text(&key.target),
            key.slice
        )?;
    }
    Ok(())
}

pub(super) fn format_confirm_text<W1: Write, W2: Write>(
    stdout: &mut W1,
    stderr: &mut W2,
    report: &ConfirmReport,
    use_color: bool,
) -> Result<(), ClaimLockError> {
    if !report.errors.is_empty() {
        return write_atomic_abort_errors(stderr, "confirm", &report.errors, use_color);
    }

    if report.confirmed.is_empty() {
        writeln!(
            stdout,
            "claimlock confirm: no matching STALE bindings found"
        )?;
        return Ok(());
    }

    for entry in &report.confirmed {
        let id_part = format_id_suffix(&entry.key.id);
        writeln!(
            stdout,
            "{} {} -> {} ({}){id_part}",
            paint("[CONFIRMED]", "32", use_color),
            sanitize_terminal_text(&entry.key.source),
            sanitize_terminal_text(&entry.key.target),
            entry.key.slice
        )?;
        if !entry.claim_text.is_empty() {
            writeln!(
                stdout,
                "  Claim: {}",
                single_line_preview(&entry.claim_text)
            )?;
        }
        if let Some(ref diff) = entry.diff {
            write_indented_diff(stdout, diff, use_color)?;
        }
    }
    writeln!(
        stdout,
        "claimlock confirm: updated {} binding(s) in {LOCKFILE_NAME}",
        report.confirmed.len()
    )?;
    Ok(())
}

pub(super) fn format_refs_text<W: Write>(
    w: &mut W,
    matches: &[RefMatch],
    query: &str,
    use_color: bool,
) -> Result<(), ClaimLockError> {
    if matches.is_empty() {
        writeln!(
            w,
            "claimlock refs: no directives reference '{}'",
            sanitize_terminal_text(query)
        )?;
        return Ok(());
    }
    for m in matches {
        let raw_badge = format!("[{}]", m.status);
        let badge = paint(&raw_badge, status_color(m.status), use_color);
        let id_part = format_id_suffix(&m.id);
        writeln!(
            w,
            "{badge} {}:{} -> {} ({}){id_part}",
            sanitize_terminal_text(&m.source),
            m.line,
            sanitize_terminal_text(&m.target),
            m.slice
        )?;
        if !m.claim_text.is_empty() {
            writeln!(w, "  Claim: {}", single_line_preview(&m.claim_text))?;
        }
    }
    Ok(())
}

pub(super) fn format_status_text<W: Write>(
    w: &mut W,
    report: &StatusReport,
    use_color: bool,
) -> Result<(), ClaimLockError> {
    if report.entries.is_empty() {
        writeln!(w, "claimlock status: no bindings found")?;
        return Ok(());
    }
    for entry in &report.entries {
        let raw_badge = format!("[{}]", entry.status);
        let badge = paint(&raw_badge, status_color(entry.status), use_color);
        let loc_buf = format_loc(&entry.source, entry.line);
        let loc = sanitize_terminal_text(&loc_buf);
        let slice_part = match entry.slice {
            Some(s) => format!(" ({s})"),
            None => String::new(),
        };
        let id_part = format_id_suffix(&entry.id);
        writeln!(
            w,
            "{badge} {loc} -> {}{slice_part}{id_part}",
            sanitize_terminal_text(&entry.target)
        )?;
    }
    let summary: Vec<String> = report
        .counts
        .iter()
        .map(|(st, count)| format!("{st}={count}"))
        .collect();
    writeln!(w, "Summary: {}", summary.join(", "))?;
    Ok(())
}

fn write_atomic_abort_errors<W: Write>(
    stderr: &mut W,
    command: &str,
    errors: &[CheckIssue],
    use_color: bool,
) -> Result<(), ClaimLockError> {
    for err in errors {
        write_issue_block(stderr, err, use_color)?;
    }
    writeln!(
        stderr,
        "claimlock {command}: aborted atomically due to {} error(s); {LOCKFILE_NAME} was not modified",
        errors.len()
    )?;
    Ok(())
}

fn write_issue_block<W: Write>(
    w: &mut W,
    issue: &CheckIssue,
    use_color: bool,
) -> Result<(), ClaimLockError> {
    let raw_badge = format!("[{}]", issue.kind);
    let badge = paint(&raw_badge, issue_color(issue.kind), use_color);
    let loc_buf = format_loc(&issue.source, issue.line);
    let loc = sanitize_terminal_text(&loc_buf);
    let slice_part = match issue.slice {
        Some(s) => format!(" ({s})"),
        None => String::new(),
    };
    let id_part = format_id_suffix(&issue.id);
    writeln!(
        w,
        "{badge} {loc} -> {}{slice_part}{id_part}",
        sanitize_terminal_text(&issue.target)
    )?;
    if !issue.claim_text.is_empty() {
        writeln!(w, "  Claim:    {}", single_line_preview(&issue.claim_text))?;
    }
    writeln!(w, "  Evidence: {}", sanitize_terminal_text(&issue.detail))?;
    if let Some(ref diff) = issue.diff {
        writeln!(w, "  Diff:")?;
        write_indented_diff(w, diff, use_color)?;
    }
    Ok(())
}

fn write_indented_diff<W: Write>(
    w: &mut W,
    diff: &str,
    use_color: bool,
) -> Result<(), ClaimLockError> {
    let trimmed = diff.strip_suffix('\n').unwrap_or(diff);
    for raw_line in trimmed.split('\n') {
        let line = sanitize_terminal_text(raw_line);
        let styled = if line.starts_with('+') && !line.starts_with("+++") {
            paint(&line, "32", use_color)
        } else if line.starts_with('-') && !line.starts_with("---") {
            paint(&line, "31", use_color)
        } else if line.starts_with("@@") {
            paint(&line, "36", use_color)
        } else {
            Cow::Borrowed(line.as_ref())
        };
        writeln!(w, "    {styled}")?;
    }
    Ok(())
}

fn format_id_suffix(id: &str) -> String {
    if id.is_empty() {
        String::new()
    } else {
        format!(" id={}", sanitize_terminal_text(id))
    }
}

fn format_loc(source: &str, line: Option<usize>) -> String {
    match line {
        Some(n) => format!("{source}:{n}"),
        None => source.to_owned(),
    }
}

fn single_line_preview(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(sanitize_terminal_text)
        .collect::<Vec<_>>()
        .join(" / ")
}

fn is_bidi_control(ch: char) -> bool {
    matches!(
        ch,
        '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
    )
}

fn is_unsafe_terminal_char(ch: char) -> bool {
    (ch.is_control() && ch != '\t') || is_bidi_control(ch)
}

/// Escapes C0/C1 control characters and Unicode `BiDi` controls (including ANSI CSI/OSC,
/// newlines, and carriage returns) so untrusted repository content cannot spoof terminal output.
/// When `preserve_newlines` is true (reserved for trusted multi-line CLI usage output from `clap`),
/// literal `\n` characters are preserved.
fn sanitize_terminal_with(text: &str, preserve_newlines: bool) -> Cow<'_, str> {
    let is_unsafe = |ch: char| !(preserve_newlines && ch == '\n') && is_unsafe_terminal_char(ch);
    if !text.chars().any(is_unsafe) {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        if is_unsafe(ch) {
            for esc in ch.escape_default() {
                out.push(esc);
            }
        } else {
            out.push(ch);
        }
    }
    Cow::Owned(out)
}

pub(super) fn sanitize_terminal_text(text: &str) -> Cow<'_, str> {
    sanitize_terminal_with(text, false)
}

pub(super) fn sanitize_terminal_multiline(text: &str) -> Cow<'_, str> {
    sanitize_terminal_with(text, true)
}

fn paint<'a>(text: &'a str, code: &str, use_color: bool) -> Cow<'a, str> {
    if use_color {
        Cow::Owned(format!("\x1b[{code}m{text}\x1b[0m"))
    } else {
        Cow::Borrowed(text)
    }
}

const fn issue_color(kind: IssueKind) -> &'static str {
    match kind {
        IssueKind::Stale | IssueKind::Unlocked | IssueKind::Orphan => "33",
        IssueKind::Broken
        | IssueKind::InvalidTarget
        | IssueKind::AmbiguousTarget
        | IssueKind::DuplicateBinding
        | IssueKind::UnsupportedSlice => "31",
    }
}

const fn status_color(status: BindingStatus) -> &'static str {
    match status {
        BindingStatus::Ok => "32",
        BindingStatus::Stale | BindingStatus::Unlocked | BindingStatus::Orphan => "33",
        BindingStatus::Broken => "31",
    }
}

#[cfg(test)]
#[path = "../../tests/unit/cli/format.rs"]
mod tests;
