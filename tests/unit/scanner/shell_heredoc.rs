use super::*;

#[test]
fn test_shell_heredoc_line_continuation_and_quoted_delims() {
    // Unquoted delimiter split across `\` line continuation (`<<EO\\\nF`)
    let step1 = start_shell_heredoc_operator("cat <<EO\\", 4, false);
    let HeredocParseStep::Continued(p1) = step1 else {
        panic!("expected Continued, got {step1:?}");
    };
    assert_eq!(
        continue_shell_heredoc_operator("F # note", p1),
        HeredocParseStep::Complete(
            HeredocSpec {
                delimiter: b"EOF".to_vec(),
                strip_tabs: false,
            },
            1,
        )
    );

    // Operator followed immediately by `\` line continuation (`<<-\\\nEOF`)
    let HeredocParseStep::Continued(p2) = start_shell_heredoc_operator("cat <<-\\", 4, false)
    else {
        panic!("expected Continued");
    };
    assert_eq!(
        continue_shell_heredoc_operator("EOF", p2),
        HeredocParseStep::Complete(
            HeredocSpec {
                delimiter: b"EOF".to_vec(),
                strip_tabs: true,
            },
            3,
        )
    );

    // Double-quoted delimiter split across `\` line continuation (`<<"EO\\\nF"`)
    let HeredocParseStep::Continued(p3) = start_shell_heredoc_operator("cat <<\"EO\\", 4, false)
    else {
        panic!("expected Continued");
    };
    assert_eq!(
        continue_shell_heredoc_operator("F\"", p3),
        HeredocParseStep::Complete(
            HeredocSpec {
                delimiter: b"EOF".to_vec(),
                strip_tabs: false,
            },
            2,
        )
    );

    // Single-quoted delimiter preserves `\` and `\n` literally
    let HeredocParseStep::Continued(p4) = start_shell_heredoc_operator("cat <<'EO\\", 4, false)
    else {
        panic!("expected Continued");
    };
    assert_eq!(
        continue_shell_heredoc_operator("F'", p4),
        HeredocParseStep::Complete(
            HeredocSpec {
                delimiter: b"EO\\\nF".to_vec(),
                strip_tabs: false,
            },
            2,
        )
    );

    // Backtick terminates delimiter inside backtick substitution, but stays literal at top level
    assert_eq!(
        start_shell_heredoc_operator("cat <<EOF`", 4, true),
        HeredocParseStep::Complete(
            HeredocSpec {
                delimiter: b"EOF".to_vec(),
                strip_tabs: false,
            },
            9,
        )
    );
    assert_eq!(
        start_shell_heredoc_operator("cat <<EOF`a`", 4, false),
        HeredocParseStep::Complete(
            HeredocSpec {
                delimiter: b"EOF`a`".to_vec(),
                strip_tabs: false,
            },
            12,
        )
    );
}

#[test]
fn test_shell_heredoc_pass47_ansic_escapes_and_locale_quoted_delims() {
    // Finding #5: `\xH`/`\xHH`, `\NNN`, `\cX` (incl. `\c\\`), `\uHHHH`, `\UHHHHHHHH`, non-UTF-8
    let (h_hex, _) = parse_shell_heredoc_operator("cat <<$'\\x45OF'", 4).unwrap();
    assert_eq!(h_hex.delimiter, b"EOF");

    let (h_hex1, _) = parse_shell_heredoc_operator("cat <<$'\\x9OF'", 4).unwrap();
    assert_eq!(h_hex1.delimiter, b"\tOF");

    let (h_oct, _) = parse_shell_heredoc_operator("cat <<$'\\105OF'", 4).unwrap();
    assert_eq!(h_oct.delimiter, b"EOF");

    let (h_oct2, _) = parse_shell_heredoc_operator("cat <<$'\\11OF'", 4).unwrap();
    assert_eq!(h_oct2.delimiter, b"\tOF");

    let (h_ctrl, _) = parse_shell_heredoc_operator("cat <<$'a\\cb'", 4).unwrap();
    assert_eq!(h_ctrl.delimiter, b"a\x02");

    let (h_ctrl_bs, _) = parse_shell_heredoc_operator("cat <<$'a\\c\\\\b'", 4).unwrap();
    assert_eq!(h_ctrl_bs.delimiter, b"a\x1cb");

    let (h_u4, _) = parse_shell_heredoc_operator("cat <<$'\\u0045OF'", 4).unwrap();
    assert_eq!(h_u4.delimiter, b"EOF");

    let (h_u8, _) = parse_shell_heredoc_operator("cat <<$'\\U00000045OF'", 4).unwrap();
    assert_eq!(h_u8.delimiter, b"EOF");

    // Raw UTF-8 bytes and non-UTF-8 byte (0xff) do not panic and preserve exact byte sequence.
    let (h_utf8, _) = parse_shell_heredoc_operator("cat <<$'\\xc3\\xa9'", 4).unwrap();
    assert_eq!(h_utf8.delimiter, "é".as_bytes());
    let (h_non_utf8, _) = parse_shell_heredoc_operator("cat <<$'\\xff'", 4).unwrap();
    assert_eq!(h_non_utf8.delimiter, vec![0xff]);
    let (h_bad_x, _) = parse_shell_heredoc_operator("cat <<$'\\xZZ'", 4).unwrap();
    assert_eq!(h_bad_x.delimiter, b"\\xZZ");

    // Finding #6: locale-quoted `<<$"..."` strips `$` prefix and unescapes like double quotes.
    let (h_loc, end_loc) = parse_shell_heredoc_operator("cat <<$\"EOF\" # note", 4).unwrap();
    assert_eq!(h_loc.delimiter, b"EOF");
    assert_eq!(end_loc, 12);

    let (h_loc_empty, _) = parse_shell_heredoc_operator("cat <<$\"\"", 4).unwrap();
    assert_eq!(h_loc_empty.delimiter, b"");

    let (h_loc_esc, _) = parse_shell_heredoc_operator("cat <<$\"E\\\"F\\O\"", 4).unwrap();
    assert_eq!(h_loc_esc.delimiter, b"E\"F\\O");

    // Escaped `\$"EOF"` keeps literal `$`.
    let (h_esc_loc, _) = parse_shell_heredoc_operator("cat <<\\$\"EOF\"", 4).unwrap();
    assert_eq!(h_esc_loc.delimiter, b"$EOF");
}
