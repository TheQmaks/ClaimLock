use std::time::Instant;

use super::*;
use crate::scanner::syntax_table::generic_comment_syntax_for_path;

fn check_line_comment(line: &[u8], pos: usize, syntax: GenericCommentSyntax) -> bool {
    is_generic_line_comment_start(line, pos, syntax, is_c_preprocessor_line(line), false)
}

#[test]
fn test_multiline_scan_parses_heredocs_and_url_schemes() {
    let (spec, end) = parse_shell_heredoc_operator("cat <<-'EOF' # note", 4).unwrap();
    assert_eq!(spec.delimiter, b"EOF");
    assert!(spec.strip_tabs);
    assert_eq!(end, 12);

    // Pass 44 #20: C/C++ suppresses URL schemes ONLY on preprocessor lines, never on goto labels;
    // config/unknown files still suppress unquoted URL schemes.
    let c_syn = generic_comment_syntax_for_path("main.c");
    let cfg_syn = generic_comment_syntax_for_path("notes.txt");
    let kt_syn = generic_comment_syntax_for_path("app.kt");

    assert!(check_line_comment(b"case 1:// hi", 7, c_syn));
    assert!(check_line_comment(b"data://claimlock: t", 5, c_syn));
    assert!(check_line_comment(b"http://claimlock: t", 5, c_syn));
    assert!(check_line_comment(b"https://x", 6, c_syn));
    assert!(!check_line_comment(b"#define U https://x", 16, c_syn));
    assert!(!check_line_comment(b"https://x", 6, cfg_syn));
    assert!(check_line_comment(b"https://x", 6, kt_syn));
}

#[test]
fn test_multiline_scan_pass43_and_pass44_url_schemes_by_dialect() {
    let c_syn = generic_comment_syntax_for_path("main.c");
    let cfg_syn = generic_comment_syntax_for_path("notes.txt");

    // Config/unknown files suppress unquoted URL schemes (without whitespace after `//`).
    for (line, pos, expected) in [
        (&b"HTTP://x"[..], 5usize, false),
        (b"git+https://x", 10, false),
        (b"custom.proto://x", 13, false),
        (b"https:// hi", 6, true),
        (b"default:// hi", 8, true),
        (b"default://hi", 8, true),
        (b"done://hi", 5, true),
        (b"public://hi", 7, true),
    ] {
        assert_eq!(check_line_comment(line, pos, cfg_syn), expected);
    }

    // C/C++ preprocessor lines still suppress unquoted URLs; non-preprocessor labels stay comments.
    for (line, pos, expected) in [
        (&b"#define U HTTP://x"[..], 15usize, false),
        (b"  #define U git+https://x", 22, false),
        (b"#define U custom.proto://x", 23, false),
        (b"HTTP://x", 5, true),
        (b"data://claimlock: a.txt", 5, true),
        (b"http://claimlock: a.txt", 5, true),
        (b"default://hi", 8, true),
    ] {
        assert_eq!(check_line_comment(line, pos, c_syn), expected);
    }
}

#[test]
fn test_multiline_scan_pass44_shell_arith_openers_and_ansic_heredocs() {
    // Pass 44 #15: `then`, `do`, `else`, and `)` open standalone `((...))`.
    for (src, pos, expected) in [
        (&b"((x<<1))"[..], 0usize, true),
        (b"if ((x<<1))", 3, true),
        (b"for((i=0))", 3, true),
        (b"if true; then((x<<1))", 13, true),
        (b"while true; do((x<<1))", 14, true),
        (b"else((x<<1))", 4, true),
        (b"case $x in a)((1<<2))", 13, true),
        (b"f()((x<<1))", 3, true),
        (b"foo((x))", 3, false),
        (b"my_then((x))", 7, false),
        (b"redo((x))", 4, false),
        (b"my_else((x))", 7, false),
    ] {
        assert_eq!(
            is_shell_standalone_arith_open(src, pos),
            expected,
            "{}",
            String::from_utf8_lossy(src)
        );
    }

    // Pass 44 #16: ANSI-C `$'...'` heredoc delimiters
    let (s1, end1) = parse_shell_heredoc_operator("cat <<$'EOF' # note", 4).unwrap();
    assert_eq!(s1.delimiter, b"EOF");
    assert!(!s1.strip_tabs);
    assert_eq!(end1, 12);

    let (s2, _) = parse_shell_heredoc_operator("cat <<-$'EOF'", 4).unwrap();
    assert_eq!(s2.delimiter, b"EOF");
    assert!(s2.strip_tabs);

    let (s3, _) = parse_shell_heredoc_operator("cat <<$'E\\'F\\\\\\t\\n'", 4).unwrap();
    assert_eq!(s3.delimiter, b"E'F\\\t\n");

    let (s4, _) = parse_shell_heredoc_operator("cat <<$''", 4).unwrap();
    assert_eq!(s4.delimiter, b"");

    // Escaped `\$'EOF'` keeps literal `$` before single-quoted `EOF`.
    let (s5, _) = parse_shell_heredoc_operator("cat <<\\$'EOF'", 4).unwrap();
    assert_eq!(s5.delimiter, b"$EOF");
}

#[test]
fn test_multiline_scan_pass44_nested_block_comment_linear_time_and_overlap() {
    // Overlapping `/*/` opens nested comment (depth 1 -> 2), does not close on shared `*`.
    let mut depth = 1usize;
    assert_eq!(advance_block_comment("/*/", &mut depth, true), None);
    assert_eq!(depth, 2);

    // Overlapping `*/*` closes inner comment (depth 2 -> 1), does not re-open on shared `/`.
    let mut depth2 = 2usize;
    assert_eq!(advance_block_comment("*/*", &mut depth2, true), None);
    assert_eq!(depth2, 1);

    // Pass 44 #3: 80,000 nested `/* ` without `*/` must complete in linear time (no O(N^2)).
    let payload = "/* ".repeat(80_000);
    let mut nested_depth = 1usize;
    let started = Instant::now();
    let res = advance_block_comment(&payload, &mut nested_depth, true);
    let elapsed = started.elapsed();
    assert_eq!(res, None);
    assert_eq!(nested_depth, 80_001);
    assert!(
        elapsed.as_millis() < 3_000,
        "expected linear scan for 80k nested /*, took {elapsed:?}"
    );
}

#[test]
fn test_multiline_scan_pass47_sql_escape_string_and_c_splice_helpers() {
    let mut out = String::new();
    assert_eq!(
        scan_sql_escape_string_close("it\\'s ''ok'' \\\\'; -- done", 0, &mut out),
        Some(16)
    );
    assert_eq!(out, "it\\'s ''ok'' \\\\'");

    let mut out2 = String::new();
    assert_eq!(
        scan_sql_escape_string_close("trailing \\", 0, &mut out2),
        None
    );

    assert_eq!(strip_c_splice_suffix("// \\"), Some("// "));
    assert_eq!(strip_c_splice_suffix("// \\\r"), Some("// "));
    assert_eq!(strip_c_splice_suffix("// \\\\"), Some("// \\"));
    assert_eq!(strip_c_splice_suffix("// \\\\\\"), Some("// \\\\"));
    assert!(slice_ends_with_spliced_star(b"/* *\\"));
    assert!(slice_ends_with_spliced_star(b"/* *\\\r"));
    assert!(!slice_ends_with_spliced_star(b"/* *\\\\"));
    assert!(is_c_splice_eol_tail(b"/\\", 1));
    assert!(is_c_splice_eol_tail(b"/\\\r", 1));
    assert!(!is_c_splice_eol_tail(b"/\\\\", 1));
}
