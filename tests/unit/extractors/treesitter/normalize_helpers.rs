use super::*;

#[test]
fn test_strip_rust_macro_sep_trivia_preserves_literals_and_strips_comments() {
    // Comments and whitespace around punctuation separators are stripped
    assert_eq!(strip_rust_macro_sep_trivia(" , "), ",");
    assert_eq!(strip_rust_macro_sep_trivia(" , /* c1 */ "), ",");
    assert_eq!(strip_rust_macro_sep_trivia(" , /* a /* b */ c */ "), ",");
    assert_eq!(strip_rust_macro_sep_trivia(" ,\n // trailing\n "), ",");
    assert_eq!(strip_rust_macro_sep_trivia(" // only comment\n "), "");

    // String, byte-string, c-string, and raw string literals preserve `//`, `/* */`, and spaces
    assert_eq!(
        strip_rust_macro_sep_trivia(" \"https://a\" "),
        "\"https://a\""
    );
    assert_eq!(
        strip_rust_macro_sep_trivia(" \"https://b\" /* c */ "),
        "\"https://b\""
    );
    assert_eq!(
        strip_rust_macro_sep_trivia(" \"a /* keep */ \\\" // b\" "),
        "\"a /* keep */ \\\" // b\""
    );
    assert_eq!(
        strip_rust_macro_sep_trivia(" b\"https://a\" "),
        "b\"https://a\""
    );
    assert_eq!(
        strip_rust_macro_sep_trivia(" c\"https://a\" "),
        "c\"https://a\""
    );
    assert_eq!(
        strip_rust_macro_sep_trivia(" r#\"https://a \"inner\" /* keep */\"# /* drop */ "),
        "r#\"https://a \"inner\" /* keep */\"#"
    );
    assert_eq!(
        strip_rust_macro_sep_trivia(" br##\"x \"# // y\"## "),
        "br##\"x \"# // y\"##"
    );
    assert_eq!(strip_rust_macro_sep_trivia(" cr#\"//\"# "), "cr#\"//\"#");

    // Char literals and lifetimes are handled accurately without confusing `'a` for a char
    assert_eq!(strip_rust_macro_sep_trivia(" '/' // comment "), "'/'");
    assert_eq!(strip_rust_macro_sep_trivia(" '\\'' /* c */ "), "'\\''");
    assert_eq!(strip_rust_macro_sep_trivia(" b'/' "), "b'/'");
    assert_eq!(strip_rust_macro_sep_trivia(" 'a /* c */ "), "'a");
    assert_eq!(strip_rust_macro_sep_trivia(" r#type // kw "), "r#type");
}

#[test]
fn test_canonicalize_plain_string_normalizes_quotes_and_skips_prefixed_or_triple() {
    assert_eq!(
        canonicalize_plain_string("'hello \"world\"'"),
        Some("\"hello \\\"world\\\"\"".to_owned())
    );
    assert_eq!(
        canonicalize_plain_string("'it\\'s'"),
        Some("\"it's\"".to_owned())
    );
    assert_eq!(
        canonicalize_plain_string("\"already\""),
        Some("\"already\"".to_owned())
    );
    assert_eq!(canonicalize_plain_string("\"\"\"triple\"\"\""), None);
    assert_eq!(canonicalize_plain_string("'''triple'''"), None);
    assert_eq!(canonicalize_plain_string("f\"prefixed\""), None);
}

#[test]
fn test_normalize_jsx_text_handles_single_and_multiline_whitespace() {
    assert_eq!(normalize_jsx_text(""), None);
    assert_eq!(normalize_jsx_text(";"), Some(";".to_owned()));
    assert_eq!(normalize_jsx_text(" "), Some(" ".to_owned()));
    assert_eq!(normalize_jsx_text("\n  \n"), None);
    assert_eq!(normalize_jsx_text("\r\n  \r\n"), None);
    assert_eq!(
        normalize_jsx_text("\n  hello\n  world\n"),
        Some("hello world".to_owned())
    );
    assert_eq!(
        normalize_jsx_text("  hello\r\n  world  "),
        Some("  hello world  ".to_owned())
    );
    // React/Babel multiline JSX trimming only strips ASCII space/tab, preserving NBSP/ideographic space
    assert_eq!(
        normalize_jsx_text("\n\u{00a0}\n"),
        Some("\u{00a0}".to_owned())
    );
    assert_eq!(
        normalize_jsx_text("\n\u{00a0}hi\n"),
        Some("\u{00a0}hi".to_owned())
    );
    assert_eq!(
        normalize_jsx_text("\n\u{3000}hi\t \n"),
        Some("\u{3000}hi".to_owned())
    );
}

#[test]
fn test_java_pass43_is_java_field_declarator_and_strip_policy_for_jep512() {
    use crate::extractors::languages::{get_language_spec, parse_source};

    // Arrange (Pass 43 #20): top-level `local_variable_declaration` under `program` is a field,
    // while one nested inside a method `block` is a local variable.
    let src = "int top = 42;\nvoid main() { int inner = 1; }\n";
    let tree = parse_source(LanguageId::Java, src).unwrap();
    let spec = get_language_spec(LanguageId::Java);
    let mut cursor = tree.walk();
    let mut found = Vec::new();
    loop {
        let node = cursor.node();
        if node.kind() == "variable_declarator" {
            let name = node
                .child_by_field_name("name")
                .unwrap()
                .utf8_text(src.as_bytes())
                .unwrap();
            let parent = node.parent().unwrap();
            let policy_applies = strip_children_policy(parent, spec, false).applies_to(node);
            found.push((
                name.to_owned(),
                is_java_field_declarator(node),
                policy_applies,
            ));
        }
        if cursor.goto_first_child() {
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                break;
            }
        }
        if cursor.node() == tree.root_node() {
            break;
        }
    }

    // Assert
    assert_eq!(
        found,
        vec![
            ("top".to_owned(), true, true),
            ("inner".to_owned(), false, false),
        ]
    );
}

#[test]
fn test_ts_tsx_pass49_using_callable_signature_strips_body_only() {
    use crate::extractors::languages::parse_source;
    use crate::extractors::treesitter::{ParsedSource, extract_from_tree_cached};
    use crate::models::SliceKind;

    let extract = |lang: LanguageId, src: &str, sym: &str, slice: SliceKind| {
        let tree = parse_source(lang, src).unwrap();
        let parsed = ParsedSource::new(lang, src.to_owned(), tree);
        extract_from_tree_cached(&parsed, Some(sym), slice, &format!("a.ts#{sym}")).unwrap()
    };

    for lang in [LanguageId::TypeScript, LanguageId::Tsx] {
        // Arrow, function_expression, wrapped arrow, and multi-declarator async arrow.
        let v1 = concat!(
            "using ufn = () => { return 1 + 1; };\n",
            "await using aufn = function() { return 1 + 1; };\n",
            "using wfn = (() => { return 1 + 1; }) as () => number;\n",
            "using a = 1, b = async <T>(x: T): Promise<number> => { return 1 + 1; };\n",
            "const nested = (x = () => { return 1 + 1; });\n",
        );
        let v2_body = concat!(
            "using ufn = () => { return 1 + 2; };\n",
            "await using aufn = function() { return 1 + 2; };\n",
            "using wfn = (() => { return 1 + 2; }) as () => number;\n",
            "using a = 1, b = async <T>(x: T): Promise<number> => { return 1 + 2; };\n",
            "const nested = (x = () => { return 1 + 2; });\n",
        );

        for sym in ["ufn", "aufn", "wfn", "b"] {
            let s1 = extract(lang, v1, sym, SliceKind::Signature);
            let s2 = extract(lang, v2_body, sym, SliceKind::Signature);
            assert_eq!(s1.canonical, s2.canonical, "{lang:?}#{sym} sig canonical");
            assert_eq!(s1.snapshot, s2.snapshot, "{lang:?}#{sym} sig snapshot");

            let b1 = extract(lang, v1, sym, SliceKind::Body);
            let b2 = extract(lang, v2_body, sym, SliceKind::Body);
            assert_ne!(
                b1.canonical, b2.canonical,
                "{lang:?}#{sym} body must differ"
            );
        }

        // Non-root assignment_expression inside `const nested = (x = () => ...)` is unchanged.
        assert_ne!(
            extract(lang, v1, "nested", SliceKind::Signature).canonical,
            extract(lang, v2_body, "nested", SliceKind::Signature).canonical,
            "{lang:?}#nested must not strip non-root assignment_expression"
        );

        // Editing params, return type, async modifier, or type args changes `(signature)`.
        let base = "using f = <T>(x: T): number => { return 1; };\n";
        let base_sig = extract(lang, base, "f", SliceKind::Signature).canonical;
        for mutated in [
            "using f = <T>(x: string): number => { return 1; };\n",
            "using f = <T>(x: T): string => { return 1; };\n",
            "using f = async <T>(x: T): number => { return 1; };\n",
            "using f = <U>(x: U): number => { return 1; };\n",
        ] {
            let mut_sig = extract(lang, mutated, "f", SliceKind::Signature).canonical;
            assert_ne!(base_sig, mut_sig, "{lang:?}: expected diff for {mutated}");
        }
    }
}
