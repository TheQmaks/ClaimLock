use super::*;

#[test]
fn test_language_for_path_case_folding_js_variants_and_unknown_extensions() {
    // Arrange & Act & Assert: supported extensions (case-insensitive)
    let supported = [
        ("app.py", LanguageId::Python),
        ("DIR/WORKER.PY", LanguageId::Python),
        ("Script.Py", LanguageId::Python),
        ("index.ts", LanguageId::TypeScript),
        ("SRC/API.TS", LanguageId::TypeScript),
        ("App.tsx", LanguageId::Tsx),
        ("components/Card.TSX", LanguageId::Tsx),
        ("util.js", LanguageId::JavaScript),
        ("util.JS", LanguageId::JavaScript),
        ("Badge.jsx", LanguageId::JavaScript),
        ("Badge.JSX", LanguageId::JavaScript),
        ("esm.mjs", LanguageId::JavaScript),
        ("ESM.MJS", LanguageId::JavaScript),
        ("legacy.cjs", LanguageId::JavaScript),
        ("LEGACY.CJS", LanguageId::JavaScript),
        ("main.go", LanguageId::Go),
        ("cmd/SERVER.GO", LanguageId::Go),
        ("lib.rs", LanguageId::Rust),
        ("SRC/MAIN.RS", LanguageId::Rust),
        ("App.java", LanguageId::Java),
        ("src/Main.JAVA", LanguageId::Java),
    ];
    for (path, expected) in supported {
        assert_eq!(language_for_path(path), Some(expected), "path={path}");
    }

    // Unknown, dotfile-only, empty, or non-code extensions return None
    let unsupported = [
        "README.md",
        "config.yaml",
        "pom.xml",
        "Makefile",
        ".py",
        ".rs",
        "file.",
        "script.rb",
        "archive.tar.gz",
        "",
    ];
    for path in unsupported {
        assert_eq!(language_for_path(path), None, "path={path}");
    }
}

#[test]
fn test_extract_comment_nodes_across_languages_ignores_strings_and_tracks_positions() {
    // Arrange
    let comment = |start_line, end_line, start_col, text: &str| CommentNode {
        start_line,
        end_line,
        start_col,
        text: text.to_owned(),
    };
    let py_src = "# top\ns = \"# not a comment\"\n  # indented\n";
    let ts_src = "// single\nconst s = \"// fake\";\n/* multi\nline */\n";
    let go_src = "package p\n// line\nconst raw = `// raw`\n/* block */\n";
    let rs_src = "// line\nlet s = \"/* fake */\";\n/* block\n   end */\n";
    let java_src = "class A {\n  // line\n  /* block */\n  String s = \"// fake\";\n}\n";

    // Act
    let py = extract_comment_nodes(LanguageId::Python, py_src);
    let ts = extract_comment_nodes(LanguageId::TypeScript, ts_src);
    let go = extract_comment_nodes(LanguageId::Go, go_src);
    let rs = extract_comment_nodes(LanguageId::Rust, rs_src);
    let java = extract_comment_nodes(LanguageId::Java, java_src);
    let empty = extract_comment_nodes(LanguageId::Rust, "fn main() {}\n");

    // Assert
    assert_eq!(
        py,
        vec![comment(1, 1, 0, "# top"), comment(3, 3, 2, "# indented")]
    );
    assert_eq!(
        ts,
        vec![
            comment(1, 1, 0, "// single"),
            comment(3, 4, 0, "/* multi\nline */"),
        ]
    );
    assert_eq!(
        go,
        vec![comment(2, 2, 0, "// line"), comment(4, 4, 0, "/* block */")]
    );
    assert_eq!(
        rs,
        vec![
            comment(1, 1, 0, "// line"),
            comment(3, 4, 0, "/* block\n   end */"),
        ]
    );
    assert_eq!(
        java,
        vec![comment(2, 2, 2, "// line"), comment(3, 3, 2, "/* block */")]
    );
    assert_eq!(empty, Vec::new());
}

#[test]
fn test_strip_quotes_and_symbol_index_helpers_edge_cases() {
    // Arrange
    let quote_cases = [
        ("\"hello\"", "hello"),
        ("'hello'", "hello"),
        ("`hello`", "hello"),
        ("  \"hello\"  ", "hello"),
        ("\t'hi'\n", "hi"),
        ("  `raw`  ", "raw"),
        ("\"'inner'\"", "'inner'"),
        ("\"\"", ""),
        ("''", ""),
        ("``", ""),
        ("\"", "\""),
        ("'", "'"),
        ("`", "`"),
        ("\"hello'", "\"hello'"),
        ("'hello\"", "'hello\""),
        ("`hello'", "`hello'"),
        ("\"unclosed", "\"unclosed"),
        ("unopened\"", "unopened\""),
        ("bare", "bare"),
        ("  bare  ", "bare"),
        ("", ""),
        ("   ", ""),
    ];

    // Act & Assert
    for (raw, expected) in quote_cases {
        assert_eq!(strip_quotes(raw), expected, "raw={raw:?}");
    }
    let tree = parse_source(LanguageId::Python, "x = 1").unwrap();
    let mut index = CachedSymbolIndex::new();
    index.push(
        SymbolScopeId::ROOT,
        "",
        CachedSymbolMatch::new(tree.root_node(), None),
    );
    let mod_scope = index.enter(SymbolScopeId::ROOT, "Mod");
    index.push(
        mod_scope,
        "x",
        CachedSymbolMatch::new(tree.root_node(), None),
    );
    assert!(!index.contains_key(""));
    assert!(!index.contains_key("Mod"));
    assert_eq!(index.get("Mod.x").unwrap().len(), 1);
}

#[test]
fn test_import_budget_does_not_commit_on_overflow_and_bounds_joined_entries() {
    // Arrange
    let mut budget = ImportBudget::default();
    let mut map = BTreeMap::new();
    let mut all = BTreeSet::new();
    let huge_mod = "m".repeat(MAX_IMPORT_BYTES);

    // Act: oversized joined insert fails without committing, leaving budget usable for small entries
    let rejected = budget.try_insert_joined(&mut map, &mut all, Some("x"), &huge_mod, "x");
    let accepted = budget.try_insert_joined(&mut map, &mut all, Some("ok"), "pkg", "ok");

    // Assert
    assert!(!rejected);
    assert!(accepted);
    assert_eq!(map.get("ok").map(String::as_str), Some("pkg.ok"));
    assert_eq!(all.len(), 1);
    assert!(all.contains("pkg.ok"));
}

#[test]
fn test_extract_comment_nodes_strips_rust_doc_comment_trailing_newlines_lf_and_crlf() {
    // Arrange
    let comment = |start_line, end_line, start_col, text: &str| CommentNode {
        start_line,
        end_line,
        start_col,
        text: text.to_owned(),
    };
    let lf_src = concat!(
        "//! inner doc\n",
        "/// outer one\n",
        "    /// indented\n",
        "///\n",
        "pub fn f() {}\n",
        "/// eof no newline",
    );
    let crlf_src = "//! inner crlf\r\n/// outer crlf\r\npub fn g() {}\r\n";

    // Act
    let lf_nodes = extract_comment_nodes(LanguageId::Rust, lf_src);
    let crlf_nodes = extract_comment_nodes(LanguageId::Rust, crlf_src);

    // Assert
    assert_eq!(
        lf_nodes,
        vec![
            comment(1, 1, 0, "//! inner doc"),
            comment(2, 2, 0, "/// outer one"),
            comment(3, 3, 4, "/// indented"),
            comment(4, 4, 0, "///"),
            comment(6, 6, 0, "/// eof no newline"),
        ]
    );
    assert_eq!(
        crlf_nodes,
        vec![
            comment(1, 1, 0, "//! inner crlf"),
            comment(2, 2, 0, "/// outer crlf"),
        ]
    );
}
