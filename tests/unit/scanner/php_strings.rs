use super::*;

#[test]
fn test_php_heredoc_and_nowdoc_open_and_close_rules() {
    // Unquoted, double-quoted, and single-quoted openers with optional whitespace
    for (line, pos, expected_label) in [
        ("$s = <<<EOF", 5usize, "EOF"),
        ("$s = <<<  \tEOF", 5, "EOF"),
        ("$s = <<<\"EOF\"", 5, "EOF"),
        ("$s = <<<\t'NOW_1'", 5, "NOW_1"),
        ("$s = b<<<'BIN_NOW'", 6, "BIN_NOW"),
        ("$s = <<<EOF   \r", 5, "EOF"),
    ] {
        let mut out = String::new();
        assert_eq!(
            try_open_php_heredoc(line, pos, &mut out),
            Some((expected_label.to_owned(), line.len())),
            "{line}"
        );
        assert_eq!(out, &line[pos..]);
    }

    // Max 256-byte label accepted; 257-byte label rejected; malformed openers rejected
    let max_label = "A".repeat(256);
    let max_open = format!("<<<{max_label}");
    let mut out_max = String::new();
    assert_eq!(
        try_open_php_heredoc(&max_open, 0, &mut out_max),
        Some((max_label, max_open.len()))
    );

    let over_label = "A".repeat(257);
    let over_open = format!("<<<{over_label}");
    for bad in [
        over_open.as_str(),
        "<<<",
        "<<<''",
        "<<<\"\"",
        "<<<123",
        "<<<'EOF\"",
        "<<<EOF; // trailing code",
        "<<<<EOF",
    ] {
        let mut out = String::new();
        assert_eq!(try_open_php_heredoc(bad, 0, &mut out), None, "{bad}");
    }

    // PHP 7.3+ flexible closing marker: optional leading spaces/tabs, non-identifier terminator
    for (line, expected_end) in [
        ("EOF", Some(3usize)),
        ("    EOF;", Some(7)),
        ("\t  EOF, // after", Some(6)),
        ("  EOF)", Some(5)),
        ("EOF_MORE", None),
        ("EOF2", None),
        ("  not EOF", None),
    ] {
        let mut out = String::new();
        assert_eq!(
            scan_php_heredoc_close(line, 0, "EOF", &mut out),
            expected_end,
            "{line}"
        );
    }
}
