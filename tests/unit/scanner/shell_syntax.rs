use super::*;

#[test]
fn test_shell_syntax_comment_boundary_keyword_and_backtick_close() {
    // #19: POSIX token-boundary operators before `#`
    for (line, pos, expected) in [
        (&b"(echo a)# c"[..], 8usize, true),
        (b"true &# c", 6, true),
        (b"true &&# c", 7, true),
        (b"false ||# c", 8, true),
        (b"echo ok |# c", 9, true),
        (b"(# c", 1, true),
        (b"echo $# c", 6, false),
        (b"echo a#b", 6, false),
    ] {
        assert_eq!(
            at_shell_comment_start(line, pos, None),
            expected,
            "{}",
            String::from_utf8_lossy(line)
        );
    }
    assert!(!at_shell_comment_start(b"# continued", 0, Some(false)));
    assert!(at_shell_comment_start(b"# continued", 0, Some(true)));

    // #20: Keyword boundary matching
    assert!(match_shell_keyword(b"case $x in", 0, b"case", None));
    assert!(!match_shell_keyword(b"my_case $x", 3, b"case", None));
    assert!(!match_shell_keyword(b"case\"$x\"", 0, b"case", None));
    assert!(match_shell_keyword(b"esac)", 0, b"esac", None));
    assert!(!match_shell_keyword(b"case", 0, b"case", Some(false)));

    // #10: Backtick comment close skips escaped \`
    assert_eq!(
        find_backtick_comment_close(b" ok` ; hi", 0, false),
        Some((3, 1, false))
    );
    assert_eq!(
        find_backtick_comment_close(b" ok \\` still`", 0, false),
        Some((12, 1, false))
    );
    assert_eq!(
        find_backtick_comment_close(b" inner\\` outer`", 0, true),
        Some((6, 2, false))
    );
}
