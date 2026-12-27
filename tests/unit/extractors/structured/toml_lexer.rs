use super::*;

#[test]
fn test_toml_lexer_strips_bom_handles_cr_strings_extra_quotes_and_atom_quotes() {
    // Arrange
    let src = "\u{FEFF}[a] # c\r\nk = \"\"\"x\"\"\"\"\"\rl = '''y'''''\na = z\"\"\"\n";
    let mut lex = TomlLexer::new(src);

    // Act
    assert_eq!(lex.peek(), TomlTok::LBracket);
    assert_eq!(lex.peek_second(), TomlTok::Atom);
    let mut tokens = Vec::new();
    loop {
        let (tok, slice) = lex.next_raw_span();
        if tok == TomlTok::Eof {
            break;
        }
        tokens.push((tok, slice));
    }

    // Assert
    assert!(tokens.contains(&(TomlTok::String, b"\"\"\"x\"\"\"\"\"".as_slice())));
    assert!(tokens.contains(&(TomlTok::String, b"'''y'''''".as_slice())));
    assert!(tokens.contains(&(TomlTok::Atom, b"z\"\"\"".as_slice())));
    assert!(tokens.contains(&(TomlTok::Comment, b"# c".as_slice())));
    assert_eq!(
        tokens
            .iter()
            .filter(|(t, _)| *t == TomlTok::Newline)
            .count(),
        4
    );
}

#[test]
fn test_hash_toml_key_segment_canonicalizes_escapes_and_rejects_malformed_keys() {
    // Arrange
    let root = Some(KEY_HASH_ROOT);

    // Act: canonical encodings of `"a"`
    let h_bare = hash_toml_key_segment(root, TomlTok::Atom, b"a").unwrap();
    let h_lit = hash_toml_key_segment(root, TomlTok::String, b"'a'").unwrap();
    let h_basic = hash_toml_key_segment(root, TomlTok::String, b"\"a\"").unwrap();
    let h_x = hash_toml_key_segment(root, TomlTok::String, b"\"\\x61\"").unwrap();
    let h_u = hash_toml_key_segment(root, TomlTok::String, b"\"\\u0061\"").unwrap();
    let h_big_u = hash_toml_key_segment(root, TomlTok::String, b"\"\\U00000061\"").unwrap();

    // Act: all single-char escapes + prefix-free separation + empty keys
    let h_esc =
        hash_toml_key_segment(root, TomlTok::String, b"\"\\b\\e\\f\\n\\r\\t\\\"\\\\\"").unwrap();
    let h_esc_lit =
        hash_toml_key_segment(root, TomlTok::String, b"'\x08\x1B\x0C\n\r\t\"\\'").unwrap();
    let h_two_seg = hash_toml_key_segment(Some(h_bare), TomlTok::Atom, b"b").unwrap();
    let h_joined = hash_toml_key_segment(root, TomlTok::Atom, b"ab").unwrap();
    let h_a_empty = hash_empty_key_segment(Some(h_bare)).unwrap();
    let h_empty_basic = hash_toml_key_segment(root, TomlTok::String, b"\"\"").unwrap();
    let h_empty_lit = hash_toml_key_segment(root, TomlTok::String, b"''").unwrap();
    let h_empty_fake = hash_empty_key_segment(root).unwrap();

    // Assert
    assert_eq!(h_bare, h_lit);
    assert_eq!(h_bare, h_basic);
    assert_eq!(h_bare, h_x);
    assert_eq!(h_bare, h_u);
    assert_eq!(h_bare, h_big_u);
    assert_eq!(h_esc, h_esc_lit);
    assert_ne!(h_two_seg, h_joined);
    assert_ne!(h_a_empty, h_bare);
    assert_eq!(h_empty_basic, h_empty_lit);
    assert_eq!(h_empty_basic, h_empty_fake);

    // Assert: invalid / malformed keys return None (fail-closed)
    for (tok, raw) in [
        (TomlTok::String, b"\"\"\"a\"\"\"".as_slice()),
        (TomlTok::String, b"'''a'''".as_slice()),
        (TomlTok::String, b"\"unclosed".as_slice()),
        (TomlTok::String, b"'unclosed".as_slice()),
        (TomlTok::String, b"\"\\\"".as_slice()),
        (TomlTok::String, b"\"\\q\"".as_slice()),
        (TomlTok::String, b"\"\\u00GG\"".as_slice()),
        (TomlTok::String, b"\"\\uD800\"".as_slice()),
        (TomlTok::Dot, b".".as_slice()),
    ] {
        assert_eq!(hash_toml_key_segment(root, tok, raw), None);
    }
    assert_eq!(hash_toml_key_segment(None, TomlTok::Atom, b"a"), None);
}
