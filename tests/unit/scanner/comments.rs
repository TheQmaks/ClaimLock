use std::fmt::Write as _;
use std::fs;

use tempfile::TempDir;

use crate::models::SliceKind;
use crate::scanner::tests::scan_file;

#[test]
fn test_generic_config_and_sql_comments_skip_quoted_markers() {
    // Arrange
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("query.sql"),
        concat!(
            "SELECT '-- claimlock: fake/in_sql.sql (exists)' AS note;\n",
            "-- Depends on orders table schema.\n",
            "-- claimlock: schema/orders.sql (body)\n",
            "SELECT * FROM orders;\n",
        ),
    )
    .unwrap();
    fs::write(
        dir.path().join("app.yaml"),
        concat!(
            "note: \"# claimlock: fake/in_yaml.py (exists)\"\n",
            "# Must stay synced with Python handler.\n",
            "# claimlock: handler/msg.py#Handler (signature)\n",
            "queue: orders\n",
        ),
    )
    .unwrap();

    // Act
    let sql = scan_file(dir.path(), "query.sql").unwrap();
    let yaml = scan_file(dir.path(), "app.yaml").unwrap();

    // Assert
    assert_eq!(sql.errors, Vec::new());
    assert_eq!(sql.directives.len(), 1);
    assert_eq!(sql.directives[0].target(), "schema/orders.sql");
    assert_eq!(
        sql.directives[0].claim_text,
        "Depends on orders table schema."
    );

    assert_eq!(yaml.errors, Vec::new());
    assert_eq!(yaml.directives.len(), 1);
    assert_eq!(yaml.directives[0].target(), "handler/msg.py#Handler");
    assert_eq!(yaml.directives[0].slice, SliceKind::Signature);
    assert_eq!(
        yaml.directives[0].claim_text,
        "Must stay synced with Python handler."
    );
}

#[test]
fn test_generic_comment_scanner_handles_multibyte_utf8_without_panic() {
    // Arrange
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("config.yaml"),
        concat!(
            "title: Привет мир 🚀\n",
            "desc: Обработка заказов # claimlock: src/app.py#TOPIC (value)\n",
        ),
    )
    .unwrap();
    fs::write(
        dir.path().join("query.sql"),
        "SELECT 'Привет' AS greeting; -- claimlock: schema/orders.sql (exists)\n",
    )
    .unwrap();

    // Act
    let yaml = scan_file(dir.path(), "config.yaml").unwrap();
    let sql = scan_file(dir.path(), "query.sql").unwrap();

    // Assert
    assert_eq!(yaml.errors, Vec::new());
    assert_eq!(yaml.directives.len(), 1);
    assert_eq!(yaml.directives[0].target(), "src/app.py#TOPIC");
    assert_eq!(sql.errors, Vec::new());
    assert_eq!(sql.directives.len(), 1);
    assert_eq!(sql.directives[0].target(), "schema/orders.sql");
}

#[test]
fn test_generic_comment_scanner_handles_urls_cli_flags_and_apostrophes() {
    // Arrange
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("deploy.yaml"),
        concat!(
            "url: https://example.com/api # claimlock: src/api.py#ENDPOINT (value)\n",
            "note: Don't retry automatically # claimlock: src/retry.py#POLICY (value)\n",
            "bad_url: http://claimlock: fake/not_a_comment.py (exists)\n",
        ),
    )
    .unwrap();
    fs::write(
        dir.path().join("Dockerfile"),
        "RUN curl --fail https://example.com # claimlock: infra/health.sh (exists)\n",
    )
    .unwrap();

    // Act
    let yaml = scan_file(dir.path(), "deploy.yaml").unwrap();
    let docker = scan_file(dir.path(), "Dockerfile").unwrap();

    // Assert
    assert_eq!(yaml.errors, Vec::new());
    assert_eq!(yaml.directives.len(), 2);
    assert_eq!(yaml.directives[0].target(), "src/api.py#ENDPOINT");
    assert_eq!(yaml.directives[1].target(), "src/retry.py#POLICY");
    assert_eq!(docker.errors, Vec::new());
    assert_eq!(docker.directives.len(), 1);
    assert_eq!(docker.directives[0].target(), "infra/health.sh");
}

#[test]
fn test_block_comments_doc_decorations_and_multiple_comments_per_line() {
    // Arrange
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("lib.rs"),
        concat!(
            "/*! Module invariant.\n",
            " * claimlock: docs/spec.md#protocol (body)\n",
            " */\n",
            "/** claimlock: src/a.rs#Foo (signature) **/\n",
            "pub struct Bar;\n",
        ),
    )
    .unwrap();
    fs::write(
        dir.path().join("query.sql"),
        concat!(
            "/* note */ -- claimlock: schema/a.sql (exists)\n",
            "/* multi\n",
            " */ -- claimlock: schema/b.sql (exists)\n",
            "/* Schema contract.\n",
            " * claimlock: schema/c.sql (body)\n",
            " */\n",
            "SELECT 1;\n",
        ),
    )
    .unwrap();

    // Act
    let rs = scan_file(dir.path(), "lib.rs").unwrap();
    let sql = scan_file(dir.path(), "query.sql").unwrap();

    // Assert
    assert_eq!(rs.errors, Vec::new());
    assert_eq!(rs.directives.len(), 2);
    assert_eq!(rs.directives[0].target(), "docs/spec.md#protocol");
    assert_eq!(rs.directives[0].claim_text, "Module invariant.");
    assert_eq!(rs.directives[1].target(), "src/a.rs#Foo");
    assert_eq!(rs.directives[1].claim_text, "pub struct Bar;");

    assert_eq!(sql.errors, Vec::new());
    assert_eq!(sql.directives.len(), 3);
    assert_eq!(sql.directives[0].target(), "schema/a.sql");
    assert_eq!(sql.directives[1].target(), "schema/b.sql");
    assert_eq!(sql.directives[2].target(), "schema/c.sql");
    assert_eq!(sql.directives[2].claim_text, "Schema contract.");
}

#[test]
fn test_comment_scanner_escaped_multibyte_and_decorations() {
    // Arrange
    let dir = TempDir::new().unwrap();
    // Escaped non-ASCII character inside double quotes must not panic on UTF-8 boundary
    fs::write(
        dir.path().join("run.sh"),
        "echo \"dir\\Я\" # claimlock: src/app.py (exists)\n",
    )
    .unwrap();
    // Line comment ending with `*/` and multi-star block continuation
    fs::write(
        dir.path().join("glob.rs"),
        concat!(
            "// matches dir/*/\n",
            "// claimlock: src/a.rs (exists)\n",
            "/*\n",
            "** claimlock: src/b.rs (exists)\n",
            "*/\n",
            "fn run() {}\n",
        ),
    )
    .unwrap();

    // Act
    let sh = scan_file(dir.path(), "run.sh").unwrap();
    let rs = scan_file(dir.path(), "glob.rs").unwrap();

    // Assert
    assert_eq!(sh.errors, Vec::new());
    assert_eq!(sh.directives.len(), 1);
    assert_eq!(sh.directives[0].target(), "src/app.py");

    assert_eq!(rs.errors, Vec::new());
    assert_eq!(rs.directives.len(), 2);
    assert_eq!(rs.directives[0].claim_text, "matches dir/*/");
    assert_eq!(rs.directives[1].target(), "src/b.rs");
}

#[test]
fn test_comment_scanner_contiguous_multi_hundred_directive_blocks_group_start_parity() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let mut rs_src = String::new();
    rs_src.push_str("// Shared sibling claim.\n");
    for i in 0..400 {
        writeln!(rs_src, "// claimlock: src/a_{i}.rs (exists)").unwrap();
    }
    rs_src.push_str("    // Indented sibling claim.\n");
    for i in 0..250 {
        writeln!(rs_src, "    // claimlock: src/b_{i}.rs (exists)").unwrap();
    }
    rs_src.push_str("/*\n");
    for i in 0..300 {
        writeln!(rs_src, " * claimlock: src/c_{i}.rs (exists)").unwrap();
    }
    rs_src.push_str(" */\npub fn anchor() {}\n");
    fs::write(dir.path().join("many.rs"), &rs_src).unwrap();

    let mut yaml_src = String::new();
    yaml_src.push_str("# YAML shared claim.\n");
    for i in 0..300 {
        writeln!(yaml_src, "# claimlock: src/y_{i}.py (exists)").unwrap();
    }
    yaml_src.push_str("key: value\n");
    fs::write(dir.path().join("many.yaml"), &yaml_src).unwrap();

    // Act
    let rs = scan_file(dir.path(), "many.rs").unwrap();
    let yaml = scan_file(dir.path(), "many.yaml").unwrap();

    // Assert
    assert_eq!(rs.errors, Vec::new());
    assert_eq!(rs.directives.len(), 950);
    for (idx, d) in rs.directives[..400].iter().enumerate() {
        assert_eq!(d.target(), format!("src/a_{idx}.rs"));
        assert_eq!(d.claim_text, "Shared sibling claim.");
    }
    for (idx, d) in rs.directives[400..650].iter().enumerate() {
        assert_eq!(d.target(), format!("src/b_{idx}.rs"));
        assert_eq!(d.claim_text, "Indented sibling claim.");
    }
    for (idx, d) in rs.directives[650..950].iter().enumerate() {
        assert_eq!(d.target(), format!("src/c_{idx}.rs"));
        assert_eq!(d.claim_text, "pub fn anchor() {}");
    }

    assert_eq!(yaml.errors, Vec::new());
    assert_eq!(yaml.directives.len(), 300);
    for (idx, d) in yaml.directives.iter().enumerate() {
        assert_eq!(d.target(), format!("src/y_{idx}.py"));
        assert_eq!(d.claim_text, "YAML shared claim.");
    }
}

#[test]
fn test_rust_doc_comment_directives_outer_inner_stacked_standalone_and_crlf() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let lf_src = concat!(
        "//! claimlock: src/inner_block.rs (exists)\n",
        "//! Inner doc line one.\n",
        "//! Inner doc line two.\n",
        "\n",
        "//! claimlock: src/inner_standalone.rs (exists)\n",
        "pub mod inner;\n",
        "\n",
        "/// claimlock: src/outer_block.rs (exists)\n",
        "/// First doc line.\n",
        "/// Second doc line.\n",
        "pub fn alpha() {}\n",
        "\n",
        "/// claimlock: src/stacked_a.rs (exists)\n",
        "/// claimlock: src/stacked_b.rs (exists)\n",
        "/// Real claim.\n",
        "pub fn beta() {}\n",
        "\n",
        "/// claimlock: src/standalone.rs (exists)\n",
        "pub fn bar() {\n",
        "    let inside = 42;\n",
        "}\n",
    );
    let crlf_src = lf_src.replace('\n', "\r\n");
    fs::write(dir.path().join("doc_lf.rs"), lf_src).unwrap();
    fs::write(dir.path().join("doc_crlf.rs"), crlf_src).unwrap();

    // Act
    let lf = scan_file(dir.path(), "doc_lf.rs").unwrap();
    let crlf = scan_file(dir.path(), "doc_crlf.rs").unwrap();

    // Assert
    let expected = [
        (
            "src/inner_block.rs",
            "Inner doc line one.\nInner doc line two.",
        ),
        ("src/inner_standalone.rs", "pub mod inner;"),
        ("src/outer_block.rs", "First doc line.\nSecond doc line."),
        ("src/stacked_a.rs", "Real claim."),
        ("src/stacked_b.rs", "Real claim."),
        ("src/standalone.rs", "pub fn bar() {"),
    ];
    for res in [&lf, &crlf] {
        assert_eq!(res.errors, Vec::new());
        let actual: Vec<(String, String)> = res
            .directives
            .iter()
            .map(|d| (d.target(), d.claim_text.clone()))
            .collect();
        let expected_vec: Vec<(String, String)> = expected
            .iter()
            .map(|&(t, c)| (t.to_owned(), c.to_owned()))
            .collect();
        assert_eq!(actual, expected_vec);
    }
}

#[test]
fn test_jenkinsfile_uses_groovy_slash_and_block_comments() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let groovy = concat!(
        "// Keep pipeline synced with app.\n",
        "// claimlock: app.py (exists)\n",
        "/*\n",
        " * Block claim.\n",
        " * claimlock: config.yaml (exists)\n",
        " */\n",
        "# claimlock: ignored.py (exists)\n",
        "pipeline {}\n",
    );
    fs::write(dir.path().join("Jenkinsfile"), groovy).unwrap();
    fs::write(dir.path().join("Jenkinsfile.deploy"), groovy).unwrap();

    // Act
    let main_res = scan_file(dir.path(), "Jenkinsfile").unwrap();
    let variant_res = scan_file(dir.path(), "Jenkinsfile.deploy").unwrap();

    // Assert
    for res in [&main_res, &variant_res] {
        assert_eq!(res.errors, Vec::new());
        let targets: Vec<String> = res
            .directives
            .iter()
            .map(crate::models::Directive::target)
            .collect();
        assert_eq!(targets, vec!["app.py", "config.yaml"]);
    }
}

#[test]
fn test_comment_scanners_strip_leading_utf8_bom_on_line_one() {
    // Arrange
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("bom.yaml"),
        "\u{FEFF}# claimlock: a.txt (exists)\nkey: val\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("bom.rs"),
        "\u{FEFF}// claimlock: b.txt (exists)\npub fn run() {}\n",
    )
    .unwrap();

    // Act
    let yaml = scan_file(dir.path(), "bom.yaml").unwrap();
    let rs = scan_file(dir.path(), "bom.rs").unwrap();

    // Assert
    assert_eq!(yaml.errors, Vec::new());
    assert_eq!(yaml.directives.len(), 1);
    assert_eq!(yaml.directives[0].target(), "a.txt");
    assert_eq!(yaml.directives[0].claim_text, "key: val");

    assert_eq!(rs.errors, Vec::new());
    assert_eq!(rs.directives.len(), 1);
    assert_eq!(rs.directives[0].target(), "b.txt");
    assert_eq!(rs.directives[0].claim_text, "pub fn run() {}");
}

#[test]
fn test_generic_comment_scanner_handles_single_quote_backslash_escapes_per_language() {
    // Arrange: languages with `\'` / `\\` single-quote escapes vs literal single-quote configs
    let dir = TempDir::new().unwrap();
    let escaped_cases = [
        (
            "sample.c",
            "char q = '\\''; // claimlock: target.txt (exists)\nchar bs = '\\\\'; /*\n * claimlock: block.txt (exists)\n */\n",
            2usize,
        ),
        (
            "sample.cpp",
            "const char q = '\\''; // claimlock: target.txt (exists)\n",
            1,
        ),
        (
            "sample.cs",
            "char q = '\\''; // claimlock: target.txt (exists)\n",
            1,
        ),
        (
            "sample.kt",
            "val q = '\\'' // claimlock: target.txt (exists)\n",
            1,
        ),
        (
            "sample.php",
            "$s = '\\''; // claimlock: target.txt (exists)\n",
            1,
        ),
        (
            "sample.rb",
            "s = '\\'' # claimlock: target.txt (exists)\n",
            1,
        ),
        (
            "sample.css",
            "a::before { content: '\\''; /* claimlock: target.txt (exists) */ }\n",
            1,
        ),
    ];
    let literal_cases = [
        (
            "cfg.yaml",
            "path: 'C:\\' # claimlock: target.txt (exists)\n",
        ),
        (
            "cfg.toml",
            "path = 'C:\\' # claimlock: target.txt (exists)\n",
        ),
        ("script.sh", "p='C:\\' # claimlock: target.txt (exists)\n"),
        (
            "query.sql",
            "SELECT 'C:\\'; -- claimlock: target.txt (exists)\n",
        ),
    ];

    // Act & Assert
    for (name, content, expected_count) in escaped_cases {
        fs::write(dir.path().join(name), content).unwrap();
        let res = scan_file(dir.path(), name).unwrap();
        assert_eq!(res.errors, Vec::new(), "{name}");
        assert_eq!(res.directives.len(), expected_count, "{name}");
    }
    for (name, content) in literal_cases {
        fs::write(dir.path().join(name), content).unwrap();
        let res = scan_file(dir.path(), name).unwrap();
        assert_eq!(res.errors, Vec::new(), "{name}");
        assert_eq!(res.directives.len(), 1, "{name}");
        assert_eq!(res.directives[0].target(), "target.txt", "{name}");
    }
}

#[test]
fn test_inline_prefix_truncated_once_for_many_directives_on_long_line() {
    // Arrange (Pass 37 #1): 200 KiB single-line prefix + 2,000 inline directives in generic & TS scanners
    let dir = TempDir::new().unwrap();
    let mut line = "a".repeat(200_000);
    for idx in 0..2_000 {
        write!(line, " /* claimlock: a.txt (exists) id=d{idx} */").unwrap();
    }
    line.push('\n');
    fs::write(dir.path().join("bomb.c"), &line).unwrap();
    fs::write(dir.path().join("bomb.js"), &line).unwrap();

    // Act
    let c_res = scan_file(dir.path(), "bomb.c").unwrap();
    let js_res = scan_file(dir.path(), "bomb.js").unwrap();

    // Assert: every directive gets a bounded 1024-byte claim_text (no untruncated 200 KiB clones)
    for (label, res) in [("bomb.c", c_res), ("bomb.js", js_res)] {
        assert_eq!(res.errors, Vec::new(), "{label}");
        assert_eq!(res.directives.len(), 2_000, "{label}");
        for d in &res.directives {
            assert_eq!(d.target(), "a.txt", "{label}");
            assert_eq!(d.claim_text.len(), 1024, "{label}");
        }
    }
}

#[test]
fn test_comment_scanner_pass42_h21_l4_nested_blocks_urls_and_kind_decorations() {
    // Arrange (Pass 42 #21 items 2, 5 and #44 / L4)
    let dir = TempDir::new().unwrap();

    // 1. Nested `/* /* ... */ */` block comments in Kotlin, Swift, Scala
    for name in ["app.kt", "app.swift", "app.scala"] {
        fs::write(
            dir.path().join(name),
            concat!(
                "/* outer /* inner */ still inside outer\n",
                " * claimlock: real_nested.txt (exists)\n",
                " */\n",
                "// claimlock: real_after_nested.txt (exists)\n",
            ),
        )
        .unwrap();
    }

    // 2. C `case 1://` is a real comment while `https://` is suppressed, AND block comments
    //    never strip foreign `#` / `--` / `//` prefixes (#44).
    fs::write(
        dir.path().join("switch.c"),
        concat!(
            "switch (x) {\n",
            "    case 1:// claimlock: real_case.txt (exists)\n",
            "        break;\n",
            "}\n",
            "#define URL https://claimlock: fake_url.txt (exists)\n",
            "#define URL2 https://example.com // claimlock: real_after_url.txt (exists)\n",
            "/*\n",
            "# claimlock: fake_hash_in_c_block.txt (exists)\n",
            "-- claimlock: fake_dash_in_c_block.txt (exists)\n",
            "// claimlock: fake_slash_in_c_block.txt (exists)\n",
            " * claimlock: real_c_block.txt (exists)\n",
            " */\n",
        ),
    )
    .unwrap();

    // 3. Tree-sitter block comments (Rust, JS) also never strip foreign `#` / `--` / `//` (#44)
    fs::write(
        dir.path().join("block.rs"),
        concat!(
            "/*\n",
            "# claimlock: fake_hash_in_rs_block.txt (exists)\n",
            "-- claimlock: fake_dash_in_rs_block.txt (exists)\n",
            "// claimlock: fake_slash_in_rs_block.txt (exists)\n",
            " * claimlock: real_rs_block.txt (exists)\n",
            " */\n",
            "/* # claimlock: fake_single_line_rs_block.txt (exists) */\n",
            "// # claimlock: fake_hash_in_rs_line.txt (exists)\n",
            "pub fn ok() {}\n",
        ),
    )
    .unwrap();

    // Act & Assert
    for name in ["app.kt", "app.swift", "app.scala"] {
        let res = scan_file(dir.path(), name).unwrap();
        assert_eq!(res.errors, Vec::new(), "{name}");
        let targets: Vec<String> = res
            .directives
            .iter()
            .map(crate::models::Directive::target)
            .collect();
        assert_eq!(
            targets,
            vec!["real_nested.txt", "real_after_nested.txt"],
            "{name}"
        );
    }

    let c_res = scan_file(dir.path(), "switch.c").unwrap();
    assert_eq!(c_res.errors, Vec::new());
    let c_targets: Vec<String> = c_res
        .directives
        .iter()
        .map(crate::models::Directive::target)
        .collect();
    assert_eq!(
        c_targets,
        vec!["real_case.txt", "real_after_url.txt", "real_c_block.txt"]
    );

    let rs_res = scan_file(dir.path(), "block.rs").unwrap();
    assert_eq!(rs_res.errors, Vec::new());
    let rs_targets: Vec<String> = rs_res
        .directives
        .iter()
        .map(crate::models::Directive::target)
        .collect();
    assert_eq!(rs_targets, vec!["real_rs_block.txt"]);
}

#[test]
fn test_comment_scanner_pass43_c_cpp_label_and_access_specifier_slash_comments() {
    // Arrange (Pass 43 #5): `default://`, `done://`, `public://`, `private://`, `protected://`
    // (with or without space after `//`) are real `//` comments, while real URL schemes stay masked.
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("labels.cpp"),
        concat!(
            "class A {\n",
            "public:// claimlock: real_public_sp.txt (exists)\n",
            "private://claimlock: real_private_tight.txt (exists)\n",
            "protected://claimlock: real_protected_tight.txt (exists)\n",
            "    void f(int x) {\n",
            "        switch (x) {\n",
            "        default:// claimlock: real_default_sp.txt (exists)\n",
            "            goto done;\n",
            "        }\n",
            "    done://claimlock: real_done_tight.txt (exists)\n",
            "        return;\n",
            "    }\n",
            "};\n",
            "switch (0) { default://claimlock: real_default_tight.txt (exists)\n}\n",
            "#define U1 https://claimlock: fake_https.txt (exists)\n",
            "#define U2 git+https://claimlock: fake_git_https.txt (exists)\n",
            "#define U3 mongodb+srv://claimlock: fake_mongo_srv.txt (exists)\n",
            "#define U4 custom.proto://claimlock: fake_custom_dot.txt (exists)\n",
            "// trailing whitespace after scheme:// is a real comment\n",
            "https:// claimlock: real_ws_after_scheme.txt (exists)\n",
        ),
    )
    .unwrap();

    // Act
    let res = scan_file(dir.path(), "labels.cpp").unwrap();

    // Assert
    assert_eq!(res.errors, Vec::new());
    let targets: Vec<String> = res
        .directives
        .iter()
        .map(crate::models::Directive::target)
        .collect();
    assert_eq!(
        targets,
        vec![
            "real_public_sp.txt",
            "real_private_tight.txt",
            "real_protected_tight.txt",
            "real_default_sp.txt",
            "real_done_tight.txt",
            "real_default_tight.txt",
            "real_ws_after_scheme.txt",
        ]
    );
}

#[test]
fn test_comment_scanner_pass44_cpp_goto_labels_and_code_dialects_keep_slash_comments() {
    // Arrange (Pass 44 #20): `data://claimlock:` and `http://claimlock:` in C/C++ and code
    // dialects are goto-label + `//` comments, while `#define` macros and config/CSS still mask URLs.
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("goto_labels.cpp"),
        concat!(
            "void f() {\n",
            "data://claimlock: real_data_goto.txt (exists)\n",
            "    goto http;\n",
            "http://claimlock: real_http_goto.txt (exists)\n",
            "    return;\n",
            "}\n",
            "#define URL https://claimlock: fake_macro_url.txt (exists)\n",
        ),
    )
    .unwrap();
    fs::write(
        dir.path().join("styles.css"),
        "body { background: url(https://claimlock: fake_css_url.txt (exists)); }\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("notes.txt"),
        "see https://claimlock: fake_txt_url.txt (exists)\n// claimlock: real_txt.txt (exists)\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("label.swift"),
        "http://claimlock: real_swift_label.txt (exists)\nfor _ in 0..<1 {}\n",
    )
    .unwrap();

    // Act
    let cpp = scan_file(dir.path(), "goto_labels.cpp").unwrap();
    let css = scan_file(dir.path(), "styles.css").unwrap();
    let txt = scan_file(dir.path(), "notes.txt").unwrap();
    let swift = scan_file(dir.path(), "label.swift").unwrap();

    // Assert
    let to_targets = |res: &crate::scanner::ScanResult| -> Vec<String> {
        res.directives
            .iter()
            .map(crate::models::Directive::target)
            .collect()
    };
    assert_eq!(cpp.errors, Vec::new());
    assert_eq!(
        to_targets(&cpp),
        vec!["real_data_goto.txt", "real_http_goto.txt"]
    );
    assert_eq!(css.errors, Vec::new());
    assert_eq!(to_targets(&css), Vec::<String>::new());
    assert_eq!(txt.errors, Vec::new());
    assert_eq!(to_targets(&txt), vec!["real_txt.txt"]);
    assert_eq!(swift.errors, Vec::new());
    assert_eq!(to_targets(&swift), vec!["real_swift_label.txt"]);
}
