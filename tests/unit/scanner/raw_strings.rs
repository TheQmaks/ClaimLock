use super::*;

fn is_cpp_digit_sep_at(src: &[u8], pos: usize) -> bool {
    let mut state = CppNumState::Ready;
    for (idx, &b) in src[..pos].iter().enumerate() {
        if b == b'\'' {
            state = state
                .accepts_digit_sep(src.get(idx + 1).copied())
                .unwrap_or(CppNumState::Ready);
        } else {
            state = state.advance(b);
        }
    }
    src.get(pos) == Some(&b'\'') && state.accepts_digit_sep(src.get(pos + 1).copied()).is_some()
}

#[test]
fn test_cpp_num_state_digit_separators_all_radixes_and_char_literals() {
    for (src, pos, expected) in [
        (&b"0xdead'beef"[..], 6usize, true),
        (b"0X1'A", 3, true),
        (b"0x1.a'b", 5, true),
        (b"0x1.a'bp+1'0", 10, true),
        (b"0x.a'bp1", 4, true),
        (b"0b10'01", 4, true),
        (b"0b2'0", 3, false),
        (b"1'000", 1, true),
        (b"0'000", 1, true),
        (b"1e1'0", 3, true),
        (b"1e+1'0", 4, true),
        (b"1.e1'0", 4, true),
        (b".5'0", 2, true),
        (b".e1'0", 3, false),
        (b"1''0", 1, false),
        (b"u8'0'", 2, false),
        (b"u8'a'", 2, false),
        (b"L'a'", 1, false),
        (b"foo0xdead'beef", 9, false),
        (b"0x'beef", 2, false),
    ] {
        assert_eq!(
            is_cpp_digit_sep_at(src, pos),
            expected,
            "{}",
            String::from_utf8_lossy(src)
        );
    }
}

#[test]
fn test_cpp_raw_string_opener_and_closer_iso_lex_rules() {
    let mut out = String::new();
    let (close_seq, next) = try_open_cpp_raw_string("R\"delim(body)delim\"", 1, &mut out).unwrap();
    assert_eq!(close_seq, ")delim\"");
    assert_eq!(next, 8);
    assert_eq!(out, "\"delim(");
    let end = scan_delimited_raw_close("R\"delim(body)delim\"", next, &close_seq, &mut out);
    assert_eq!(end, Some(19));

    // Encoding prefixes u8R / uR / UR / LR and max 16-byte delimiter
    for prefix in ["R", "u8R", "uR", "UR", "LR"] {
        let s = format!("{prefix}\"0123456789abcdef(x)0123456789abcdef\"");
        let q = prefix.len();
        let mut buf = String::new();
        let res = try_open_cpp_raw_string(&s, q, &mut buf);
        assert!(res.is_some(), "{s}");
    }

    // Rejects: 17-byte delimiter, whitespace/backslash/paren in delimiter, identifier before R
    for (s, q) in [
        ("R\"0123456789abcdefg(x)\"", 1),
        ("R\"bad space(x)\"", 1),
        ("R\"bad\\bs(x)\"", 1),
        ("R\"bad)p(x)\"", 1),
        ("FOOR\"(x)\"", 4),
        ("my_u8R\"(x)\"", 6),
    ] {
        let mut buf = String::new();
        assert!(try_open_cpp_raw_string(s, q, &mut buf).is_none(), "{s}");
    }
}

#[test]
fn test_swift_raw_string_opener_and_closer_hashes_and_escapes() {
    let mut out = String::new();
    assert_eq!(
        try_open_swift_raw_string("#\"a\"#", 0, &mut out),
        SwiftHashStep::Opened {
            hashes: 1,
            triple: false,
            next_pos: 2,
        }
    );
    assert_eq!(
        scan_swift_raw_close("#\"a\"#", 2, 1, false, &mut out),
        Some(5)
    );

    // Plain `#if` consumes `#` run without opening raw string.
    let mut out2 = String::new();
    assert_eq!(
        try_open_swift_raw_string("###if", 0, &mut out2),
        SwiftHashStep::PlainHashes(3)
    );

    // Escaped `\#"` stays inside, `\#\"#` closes, `\"#` closes (plain `\` is literal).
    let mut out3 = String::new();
    assert_eq!(
        scan_swift_raw_close("#\"a\\#\"#b\"#", 2, 1, false, &mut out3),
        Some(10)
    );
    let mut out4 = String::new();
    assert_eq!(
        scan_swift_raw_close("#\"a\\#\\\"# // ok", 2, 1, false, &mut out4),
        Some(8)
    );
    let mut out5 = String::new();
    assert_eq!(
        scan_swift_raw_close("#\"a\\\"# // ok", 2, 1, false, &mut out5),
        Some(6)
    );

    // Triple raw matches exact `#` count.
    let mut out6 = String::new();
    assert_eq!(
        scan_swift_raw_close("##\"\"\"a\"\"\"#b\"\"\"##", 5, 2, true, &mut out6),
        Some(16)
    );
}

#[test]
fn test_dotenv_value_start_detection() {
    assert!(is_dotenv_value_start(b"KEY=\"v\"", 4));
    assert!(is_dotenv_value_start(b"export KEY = 'v'", 13));
    assert!(!is_dotenv_value_start(b"KEY=hello \"world", 10));
    assert!(!is_dotenv_value_start(b"KEY=don't", 7));
    assert!(!is_dotenv_value_start(b"KEY=a=\"b\"", 6));
    assert!(!is_dotenv_value_start(b"=\"v\"", 1));
}

#[test]
fn test_pass45_swift_interp_step_and_pass47_sql_helpers() {
    let mut out = String::new();
    assert_eq!(
        scan_swift_raw_step("#\"a \\#(x)\"#", 2, 1, false, true, &mut out),
        SwiftRawStep::InterpOpen(7)
    );
    let mut out2 = String::new();
    assert_eq!(
        scan_swift_raw_step("\"a \\(x)\"", 1, 0, false, true, &mut out2),
        SwiftRawStep::InterpOpen(5)
    );
    // Escaped `\#\(` does not open interpolation
    let mut out3 = String::new();
    assert_eq!(
        scan_swift_raw_step("#\"a \\#\\(x)\"#", 2, 1, false, true, &mut out3),
        SwiftRawStep::Closed(12)
    );

    // Pass 47 #9: PostgreSQL dollar-quoted openers and `E'...'` prefix detection
    let mut sql_out = String::new();
    assert_eq!(
        try_open_sql_dollar_quote("AS $$body$$", 3, &mut sql_out),
        Some(("$$".to_owned(), 5))
    );
    let mut sql_out2 = String::new();
    assert_eq!(
        try_open_sql_dollar_quote("AS $fn_1$body$fn_1$", 3, &mut sql_out2),
        Some(("$fn_1$".to_owned(), 9))
    );
    // Rejects: digit-starting tag `$1$`, identifier-embedded `a$b$c`, unclosed `$tag`, >256-byte tag
    let overlong = format!("${}$", "a".repeat(257));
    for (src, pos) in [
        ("$1$2", 0usize),
        ("a$b$c", 1),
        ("SELECT $foo", 7),
        (overlong.as_str(), 0),
    ] {
        let mut buf = String::new();
        assert_eq!(try_open_sql_dollar_quote(src, pos, &mut buf), None, "{src}");
    }

    assert!(is_sql_escape_string_prefix(b"SELECT E'hi'", 8));
    assert!(is_sql_escape_string_prefix(b"SELECT e'hi'", 8));
    assert!(is_sql_escape_string_prefix(b"E'hi'", 1));
    assert!(!is_sql_escape_string_prefix(b"SELECT TABLE'x'", 12));
    assert!(!is_sql_escape_string_prefix(b"SELECT _E'x'", 9));

    // Pass 47 #21: `CppNumState::can_precede_digit_sep`
    assert!(CppNumState::DecInt.can_precede_digit_sep());
    assert!(CppNumState::HexInt.can_precede_digit_sep());
    assert!(CppNumState::BinInt.can_precede_digit_sep());
    assert!(!CppNumState::Ident.can_precede_digit_sep());
    assert!(!CppNumState::Ready.can_precede_digit_sep());
}

#[test]
fn test_pass48_swift_single_line_triple_and_cpp_spliced_raw_prefix() {
    // Pass 48 #11: Swift `#"""#` / `#"""hello""#` are single-line extended raw strings
    let mut sw1 = String::new();
    assert_eq!(
        try_open_swift_raw_string("let q = #\"\"\"#", 8, &mut sw1),
        SwiftHashStep::Opened {
            hashes: 1,
            triple: false,
            next_pos: 10,
        }
    );
    let mut sw2 = String::new();
    assert_eq!(
        try_open_swift_raw_string("let q = #\"\"\"   ", 8, &mut sw2),
        SwiftHashStep::Opened {
            hashes: 1,
            triple: true,
            next_pos: 12,
        }
    );

    // Pass 48 #12: C++ spliced raw string prefix carry
    assert_eq!(
        cpp_raw_prefix_before_splice(CppRawPrefixState::None, b"const char *s = R\\", 17),
        CppRawPrefixState::Ready
    );
    assert_eq!(
        cpp_raw_prefix_before_splice(CppRawPrefixState::None, b"auto s = u8\\", 11),
        CppRawPrefixState::U8
    );
    assert_eq!(
        cpp_raw_prefix_before_splice(CppRawPrefixState::U8, b"R\\", 1),
        CppRawPrefixState::Ready
    );
    assert_eq!(
        cpp_raw_prefix_before_splice(CppRawPrefixState::None, b"foo\\", 3),
        CppRawPrefixState::Blocked
    );
    let mut cpp_out = String::new();
    assert!(
        try_open_cpp_raw_string_with_carried(
            "\"(body)\"",
            0,
            CppRawPrefixState::Ready,
            &mut cpp_out
        )
        .is_some()
    );
    assert!(
        try_open_cpp_raw_string_with_carried(
            "R\"(body)\"",
            1,
            CppRawPrefixState::Blocked,
            &mut cpp_out
        )
        .is_none()
    );
}
