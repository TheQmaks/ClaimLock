use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fs;

use tempfile::TempDir;

use super::{
    format_confirm_text, format_lock_text, format_refs_text, format_status_text, issue_color,
    paint, sanitize_terminal_multiline, sanitize_terminal_text, single_line_preview, status_color,
    write_indented_diff,
};
use crate::cli::run_cli_with_color;
use crate::config::CONFIG_FILE_NAME;
use crate::engine::{ConfirmEntry, ConfirmReport, LockReport, StatusEntry, StatusReport};
use crate::models::{BindingKey, BindingStatus, CheckIssue, IssueKind, RefMatch, SliceKind};
use crate::test_support::run_cli_capture;

#[test]
fn test_cli_text_output_escapes_ansi_control_chars_and_supports_color() {
    // Arrange: claim and target string contain ANSI escape + CR spoofing payload
    let dir = TempDir::new().unwrap();
    fs::create_dir_all(dir.path().join("src")).unwrap();
    fs::create_dir_all(dir.path().join("docs")).unwrap();
    fs::write(dir.path().join("src/app.py"), "MSG = 'safe'\n").unwrap();
    fs::write(
        dir.path().join("docs/guide.md"),
        "Claim \x1b[31mSPOOF\x1b[0m. <!-- claimlock: src/app.py#MSG (value) -->\n",
    )
    .unwrap();
    let (code, _, _) = run_cli_capture(dir.path(), &["lock"]);
    assert_eq!(code, 0);
    fs::write(
        dir.path().join("src/app.py"),
        "MSG = 'evil\x1b]52;c;AAAA\x07'\n",
    )
    .unwrap();

    // Act: non-color check output must contain ZERO raw ESC or BEL bytes
    let (code, plain_out, _) = run_cli_capture(dir.path(), &["check"]);

    // Assert
    assert_eq!(code, 1);
    assert!(!plain_out.contains('\x1b'));
    assert!(!plain_out.contains('\x07'));
    assert!(plain_out.contains("\\u{1b}[31mSPOOF"));
    assert!(plain_out.contains("\\u{1b}]52;c;AAAA\\u{7}"));

    // Act: color-enabled check output paints badge with ANSI while still escaping untrusted payload
    let mut color_out = Vec::new();
    let mut color_err = Vec::new();
    let code = run_cli_with_color(
        ["claimlock", "check"],
        dir.path(),
        true,
        &mut color_out,
        &mut color_err,
    );
    let color_str = String::from_utf8(color_out).unwrap();

    // Assert
    assert_eq!(code, 1);
    assert!(color_str.contains("\x1b[33m[STALE]\x1b[0m"));
    assert!(color_str.contains("\\u{1b}]52;c;AAAA\\u{7}"));
}

#[test]
fn test_format_stderr_sanitizes_ansi_and_bidi_controls() {
    // Arrange: inject ANSI ESC and Unicode BiDi RLO (\u{202e}) into an unknown .claimlock.toml key
    // so serde's `deny_unknown_fields` message carries the raw controls into stderr formatting.
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join(CONFIG_FILE_NAME),
        "\"bad_\\u001b[31m\u{202e}key\" = true\n",
    )
    .unwrap();

    // Act: stderr error output must escape both ESC and BiDi controls
    let (code, _, err) = run_cli_capture(dir.path(), &["check"]);
    assert_eq!(code, 2);
    assert!(!err.contains('\x1b'));
    assert!(!err.contains('\u{202e}'));
    assert!(err.contains("\\u{1b}") && err.contains("\\u{202e}"));
}

#[test]
fn test_sanitize_and_paint_borrow_clean_inputs_without_allocating() {
    assert!(matches!(
        sanitize_terminal_text("plain text\twith tab"),
        Cow::Borrowed("plain text\twith tab")
    ));
    assert!(matches!(
        sanitize_terminal_multiline("line1\nline2"),
        Cow::Borrowed("line1\nline2")
    ));
    assert_eq!(sanitize_terminal_text("a\nb").as_ref(), "a\\nb");
    assert_eq!(
        sanitize_terminal_multiline("a\n\x1b[31mb").as_ref(),
        "a\n\\u{1b}[31mb"
    );
    assert!(matches!(paint("[OK]", "32", false), Cow::Borrowed("[OK]")));
    assert_eq!(paint("[OK]", "32", true).as_ref(), "\x1b[32m[OK]\x1b[0m");
}

#[test]
fn test_format_lock_text_dry_run_pruned_and_stale_warnings() {
    // Arrange
    let report = LockReport {
        added: vec![BindingKey {
            source: "docs/a.md".to_owned(),
            target: "src/a.py#X".to_owned(),
            slice: SliceKind::Value,
            id: String::new(),
        }],
        pruned: vec![BindingKey {
            source: "docs/b.md".to_owned(),
            target: "src/b.py#Y".to_owned(),
            slice: SliceKind::Body,
            id: "old".to_owned(),
        }],
        untouched_stale: vec![CheckIssue {
            kind: IssueKind::Stale,
            source: "docs/c.md".to_owned(),
            line: Some(7),
            target: "src/c.py#Z".to_owned(),
            slice: Some(SliceKind::Value),
            claim_text: "Old claim.".to_owned(),
            detail: "drifted".to_owned(),
            diff: None,
            id: "s1".to_owned(),
        }],
        errors: Vec::new(),
        wrote_lockfile: false,
    };
    let expected_dry_out = concat!(
        "claimlock lock: would update (+1 added, -1 pruned, 1 stale untouched)\n",
        "  + docs/a.md -> src/a.py#X (value)\n",
        "  - docs/b.md -> src/b.py#Y (body) id=old\n",
    );
    let expected_dry_err = concat!(
        "warning: left 1 STALE binding(s) untouched (inspect diffs and run `claimlock confirm`):\n",
        "  [STALE] docs/c.md:7 -> src/c.py#Z id=s1\n",
    );
    let expected_live_out = concat!(
        "claimlock lock: locked (+1 added, -1 pruned, 1 stale untouched)\n",
        "  + docs/a.md -> src/a.py#X (value)\n",
        "  - docs/b.md -> src/b.py#Y (body) id=old\n",
    );

    // Act
    let (mut dry_out, mut dry_err) = (Vec::new(), Vec::new());
    format_lock_text(&mut dry_out, &mut dry_err, &report, true, false).unwrap();
    let (mut live_out, mut live_err) = (Vec::new(), Vec::new());
    format_lock_text(&mut live_out, &mut live_err, &report, false, false).unwrap();

    // Assert
    assert_eq!(String::from_utf8(dry_out).unwrap(), expected_dry_out);
    assert_eq!(String::from_utf8(dry_err).unwrap(), expected_dry_err);
    assert_eq!(String::from_utf8(live_out).unwrap(), expected_live_out);
    assert_eq!(String::from_utf8(live_err).unwrap(), expected_dry_err);
}

#[test]
fn test_format_lock_text_aborts_atomically_on_errors() {
    // Arrange
    let report = LockReport {
        errors: vec![CheckIssue {
            kind: IssueKind::Broken,
            source: "docs/bad.md".to_owned(),
            line: Some(4),
            target: "src/app.py#missing".to_owned(),
            slice: Some(SliceKind::Body),
            claim_text: "Missing symbol.".to_owned(),
            detail: "symbol not found".to_owned(),
            diff: None,
            id: String::new(),
        }],
        ..LockReport::default()
    };
    let expected_err = concat!(
        "\x1b[31m[BROKEN]\x1b[0m docs/bad.md:4 -> src/app.py#missing (body)\n",
        "  Claim:    Missing symbol.\n",
        "  Evidence: symbol not found\n",
        "claimlock lock: aborted atomically due to 1 error(s); claimlock.lock was not modified\n",
    );

    // Act
    let (mut out, mut err) = (Vec::new(), Vec::new());
    format_lock_text(&mut out, &mut err, &report, false, true).unwrap();

    // Assert
    assert_eq!(String::from_utf8(out).unwrap(), "");
    assert_eq!(String::from_utf8(err).unwrap(), expected_err);
}

#[test]
fn test_format_confirm_text_empty_error_abort_and_colored_entry() {
    // Arrange
    let empty_report = ConfirmReport::default();
    let err_report = ConfirmReport {
        errors: vec![CheckIssue {
            kind: IssueKind::InvalidTarget,
            source: "docs/bad.md".to_owned(),
            line: Some(2),
            target: "../escape.py".to_owned(),
            slice: None,
            claim_text: String::new(),
            detail: "escapes repo".to_owned(),
            diff: None,
            id: String::new(),
        }],
        ..ConfirmReport::default()
    };
    let confirmed_report = ConfirmReport {
        confirmed: vec![ConfirmEntry {
            key: BindingKey {
                source: "docs/a.md".to_owned(),
                target: "src/a.py#X".to_owned(),
                slice: SliceKind::Value,
                id: "primary".to_owned(),
            },
            claim_text: "Line one\n\nLine two".to_owned(),
            diff: Some("-1\n+2\n".to_owned()),
        }],
        errors: Vec::new(),
        wrote_lockfile: true,
    };
    let expected_abort = concat!(
        "[INVALID_TARGET] docs/bad.md:2 -> ../escape.py\n",
        "  Evidence: escapes repo\n",
        "claimlock confirm: aborted atomically due to 1 error(s); claimlock.lock was not modified\n",
    );
    let expected_confirmed = concat!(
        "\x1b[32m[CONFIRMED]\x1b[0m docs/a.md -> src/a.py#X (value) id=primary\n",
        "  Claim: Line one / Line two\n",
        "    \x1b[31m-1\x1b[0m\n",
        "    \x1b[32m+2\x1b[0m\n",
        "claimlock confirm: updated 1 binding(s) in claimlock.lock\n",
    );

    // Act
    let (mut empty_out, mut empty_err) = (Vec::new(), Vec::new());
    format_confirm_text(&mut empty_out, &mut empty_err, &empty_report, false).unwrap();
    let (mut abort_out, mut abort_err) = (Vec::new(), Vec::new());
    format_confirm_text(&mut abort_out, &mut abort_err, &err_report, false).unwrap();
    let (mut ok_out, mut ok_err) = (Vec::new(), Vec::new());
    format_confirm_text(&mut ok_out, &mut ok_err, &confirmed_report, true).unwrap();

    // Assert
    assert_eq!(
        String::from_utf8(empty_out).unwrap(),
        "claimlock confirm: no matching STALE bindings found\n"
    );
    assert_eq!(String::from_utf8(empty_err).unwrap(), "");
    assert_eq!(String::from_utf8(abort_out).unwrap(), "");
    assert_eq!(String::from_utf8(abort_err).unwrap(), expected_abort);
    assert_eq!(String::from_utf8(ok_out).unwrap(), expected_confirmed);
    assert_eq!(String::from_utf8(ok_err).unwrap(), "");
}

#[test]
fn test_format_refs_text_empty_and_ansi_colored_matches() {
    // Arrange
    let matches = vec![
        RefMatch {
            source: "docs/a.md".to_owned(),
            line: 5,
            target: "src/app.py#X".to_owned(),
            slice: SliceKind::Value,
            status: BindingStatus::Ok,
            claim_text: "First\nSecond".to_owned(),
            id: "main".to_owned(),
        },
        RefMatch {
            source: "docs/b.md".to_owned(),
            line: 9,
            target: "src/app.py#Y".to_owned(),
            slice: SliceKind::Body,
            status: BindingStatus::Stale,
            claim_text: String::new(),
            id: String::new(),
        },
        RefMatch {
            source: "docs/c.md".to_owned(),
            line: 11,
            target: "src/app.py#Z".to_owned(),
            slice: SliceKind::Exists,
            status: BindingStatus::Broken,
            claim_text: String::new(),
            id: String::new(),
        },
    ];
    let expected_empty = "claimlock refs: no directives reference 'src/app.py\\u{1b}[31m'\n";
    let expected_colored = concat!(
        "\x1b[32m[OK]\x1b[0m docs/a.md:5 -> src/app.py#X (value) id=main\n",
        "  Claim: First / Second\n",
        "\x1b[33m[STALE]\x1b[0m docs/b.md:9 -> src/app.py#Y (body)\n",
        "\x1b[31m[BROKEN]\x1b[0m docs/c.md:11 -> src/app.py#Z (exists)\n",
    );

    // Act
    let mut empty_out = Vec::new();
    format_refs_text(&mut empty_out, &[], "src/app.py\x1b[31m", true).unwrap();
    let mut colored_out = Vec::new();
    format_refs_text(&mut colored_out, &matches, "src/app.py", true).unwrap();

    // Assert
    assert_eq!(String::from_utf8(empty_out).unwrap(), expected_empty);
    assert_eq!(String::from_utf8(colored_out).unwrap(), expected_colored);
}

#[test]
fn test_format_status_text_empty_and_handles_missing_slice_and_line() {
    // Arrange
    let empty_report = StatusReport::default();
    let report = StatusReport {
        entries: vec![
            StatusEntry {
                source: "docs/bad.md".to_owned(),
                line: Some(3),
                target: "../escape.py".to_owned(),
                slice: None,
                status: BindingStatus::Broken,
                claim_text: String::new(),
                id: String::new(),
            },
            StatusEntry {
                source: "docs/old.md".to_owned(),
                line: None,
                target: "src/app.py#X".to_owned(),
                slice: Some(SliceKind::Value),
                status: BindingStatus::Orphan,
                claim_text: String::new(),
                id: "legacy".to_owned(),
            },
        ],
        counts: BTreeMap::from([(BindingStatus::Broken, 1), (BindingStatus::Orphan, 1)]),
    };
    let expected_non_empty = concat!(
        "\x1b[31m[BROKEN]\x1b[0m docs/bad.md:3 -> ../escape.py\n",
        "\x1b[33m[ORPHAN]\x1b[0m docs/old.md -> src/app.py#X (value) id=legacy\n",
        "Summary: BROKEN=1, ORPHAN=1\n",
    );

    // Act
    let mut empty_out = Vec::new();
    format_status_text(&mut empty_out, &empty_report, false).unwrap();
    let mut non_empty_out = Vec::new();
    format_status_text(&mut non_empty_out, &report, true).unwrap();

    // Assert
    assert_eq!(
        String::from_utf8(empty_out).unwrap(),
        "claimlock status: no bindings found\n"
    );
    assert_eq!(
        String::from_utf8(non_empty_out).unwrap(),
        expected_non_empty
    );
}

#[test]
fn test_write_indented_diff_ansi_colors_changes_and_hunks_but_not_headers() {
    // Arrange
    let diff = concat!(
        "--- a/src/a.py (locked)\n",
        "+++ b/src/a.py (current)\n",
        "@@ -1,3 +1,3 @@\n",
        " context\n",
        "-old\n",
        "+new\n",
    );
    let expected_color = concat!(
        "    --- a/src/a.py (locked)\n",
        "    +++ b/src/a.py (current)\n",
        "    \x1b[36m@@ -1,3 +1,3 @@\x1b[0m\n",
        "     context\n",
        "    \x1b[31m-old\x1b[0m\n",
        "    \x1b[32m+new\x1b[0m\n",
    );
    let expected_plain = concat!(
        "    --- a/src/a.py (locked)\n",
        "    +++ b/src/a.py (current)\n",
        "    @@ -1,3 +1,3 @@\n",
        "     context\n",
        "    -old\n",
        "    +new\n",
    );

    // Act
    let mut color_out = Vec::new();
    write_indented_diff(&mut color_out, diff, true).unwrap();
    let mut plain_out = Vec::new();
    write_indented_diff(&mut plain_out, diff, false).unwrap();

    // Assert
    assert_eq!(String::from_utf8(color_out).unwrap(), expected_color);
    assert_eq!(String::from_utf8(plain_out).unwrap(), expected_plain);
}

#[test]
fn test_single_line_preview_joins_multiline_text_and_sanitizes() {
    // Arrange
    let multiline = "  first line \n\n  \t \n  second\x1b[31m line  \nthird line";
    let expected = "first line / second\\u{1b}[31m line / third line";

    // Act
    let preview = single_line_preview(multiline);
    let empty_preview = single_line_preview("  \n\t\n ");

    // Assert
    assert_eq!(preview, expected);
    assert_eq!(empty_preview, "");
}

#[test]
fn test_issue_color_and_status_color_cover_all_variants() {
    // Arrange
    let expected_issue_colors = ["33", "33", "33", "31", "31", "31", "31", "31"];
    let issues = [
        IssueKind::Stale,
        IssueKind::Unlocked,
        IssueKind::Orphan,
        IssueKind::Broken,
        IssueKind::InvalidTarget,
        IssueKind::AmbiguousTarget,
        IssueKind::DuplicateBinding,
        IssueKind::UnsupportedSlice,
    ];
    let expected_status_colors = ["32", "33", "33", "33", "31"];
    let statuses = [
        BindingStatus::Ok,
        BindingStatus::Stale,
        BindingStatus::Unlocked,
        BindingStatus::Orphan,
        BindingStatus::Broken,
    ];

    // Act
    let actual_issue_colors = issues.map(issue_color);
    let actual_status_colors = statuses.map(status_color);

    // Assert
    assert_eq!(actual_issue_colors, expected_issue_colors);
    assert_eq!(actual_status_colors, expected_status_colors);
}

#[test]
fn test_stderr_escapes_newlines_from_repo_derived_lockfile_errors() {
    // Arrange: duplicate lockfile target embedding newlines to spoof a terminal "ok" line
    let dir = TempDir::new().unwrap();
    let target = "src/app.py\\n\\nclaimlock: ok (0 issues)";
    let lockfile = format!(
        "version = 1\n\n\
         [[bindings]]\nsource = \"docs/a.md\"\ntarget = \"{target}\"\nslice = \"exists\"\nsig = \"sha256:00000000000000000000000000000000\"\n\n\
         [[bindings]]\nsource = \"docs/a.md\"\ntarget = \"{target}\"\nslice = \"exists\"\nsig = \"sha256:00000000000000000000000000000000\"\n"
    );
    fs::write(dir.path().join(crate::lockfile::LOCKFILE_NAME), lockfile).unwrap();

    // Act
    let (code, _, err) = run_cli_capture(dir.path(), &["check"]);

    // Assert: stderr is a single line with embedded newlines escaped as `\n`
    assert_eq!(code, 2);
    assert_eq!(
        err.lines().count(),
        1,
        "repo-derived stderr error must not span spoofed lines: {err:?}"
    );
    assert!(err.contains("\\n\\nclaimlock: ok"));
}
