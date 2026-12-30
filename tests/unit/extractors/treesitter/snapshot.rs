use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use tempfile::TempDir;

use super::{
    dedent_block, extract_comment_stripped_text, extract_node_signature, is_go_compiler_directive,
};
use crate::extractors::languages::{LanguageId, MAX_AST_DEPTH, get_language_spec, parse_source};
use crate::extractors::treesitter::tests::extract_ok;
use crate::models::SliceKind;

#[test]
fn test_dedent_block_handles_multibyte_unicode_whitespace_without_panic() {
    // Arrange: NBSP (\u{00A0}) is 2 UTF-8 bytes; min_indent is 3 spaces on line 2,
    // which lands inside the second NBSP (bytes 2..4) on line 1.
    let input = "\u{00A0}\u{00A0}\n   fn ok() {}\n";

    // Act
    let result = dedent_block(input);

    // Assert
    assert!(result.contains("fn ok() {}"));
}

#[test]
fn test_comment_stripped_body_snapshots_for_whole_file_and_symbols() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let java_f = dir.path().join("SerializedName.java");
    let ts_f = dir.path().join("vite.config.ts");
    let go_f = dir.path().join("iface.go");
    let py_f = dir.path().join("worker.py");
    let license_header = format!(
        "/*\n{} */\n",
        " * Copyright (C) 2008 Example Corp. Licensed under Apache 2.0.\n".repeat(60)
    );
    fs::write(
        &java_f,
        format!(
            "{license_header}package com.example.annotations;\n\n/**\n * Annotation Javadoc.\n */\npublic @interface SerializedName {{\n  /** Field doc */\n  String value();\n}}\n"
        ),
    )
    .unwrap();
    fs::write(
        &ts_f,
        "// Vite config header\nimport { defineConfig } from 'vite'\n/* block note */\nexport default defineConfig({\n  // dev server port\n  port: 5173,\n})\n",
    )
    .unwrap();
    fs::write(
        &go_f,
        concat!(
            "package client\n",
            "type Client interface {\n",
            "    // Do sends an HTTP request.\n",
            "    Do(path string) error\n",
            "}\n",
            "const (\n",
            "    Merge = iota // first\n",
            "    Rebase       // second\n",
            ")\n",
        ),
    )
    .unwrap();
    fs::write(
        &py_f,
        "\"\"\"Module doc.\"\"\"\n# header\ndef run(x: int) -> int:\n    \"\"\"Run task.\"\"\"\n    # step\n    return x + 1\n",
    )
    .unwrap();

    // Act
    let java_body = extract_ok(&java_f, "SerializedName.java", None, SliceKind::Body);
    let ts_body = extract_ok(&ts_f, "vite.config.ts", None, SliceKind::Body);
    let go_iface = extract_ok(&go_f, "iface.go", Some("Client"), SliceKind::Body);
    let go_rebase = extract_ok(&go_f, "iface.go", Some("Rebase"), SliceKind::Body);
    let py_file = extract_ok(&py_f, "worker.py", None, SliceKind::Body);
    let py_fn = extract_ok(&py_f, "worker.py", Some("run"), SliceKind::Body);

    // Assert
    let java_snap = java_body.snapshot.as_deref().unwrap();
    assert!(!java_body.snapshot_truncated);
    assert!(java_snap.starts_with("package com.example.annotations;"));
    assert!(!java_snap.contains("Copyright"));
    assert!(!java_snap.contains("Javadoc"));
    assert!(java_snap.contains("\n  String value();"));

    let ts_snap = ts_body.snapshot.as_deref().unwrap();
    assert!(!ts_snap.contains("Vite config header"));
    assert!(!ts_snap.contains("block note"));
    assert!(!ts_snap.contains("dev server port"));
    assert!(ts_snap.contains("  port: 5173,"));

    let go_snap = go_iface.snapshot.as_deref().unwrap();
    assert!(!go_snap.contains("Do sends"));
    assert!(go_snap.contains("    Do(path string) error"));
    assert_eq!(
        go_rebase.snapshot.as_deref(),
        Some("Rebase /* = iota (iota = 1) */")
    );

    let py_file_snap = py_file.snapshot.as_deref().unwrap();
    assert!(!py_file_snap.contains("Module doc"));
    assert!(!py_file_snap.contains("Run task"));
    assert!(!py_file_snap.contains("# step"));
    assert_eq!(
        py_fn.snapshot.as_deref(),
        Some("def run(x: int) -> int:\n    return x + 1")
    );
}

fn write_go_directive_fixtures(dir: &Path) -> (PathBuf, PathBuf, PathBuf) {
    let f1 = dir.join("certs1.go");
    let f2 = dir.join("certs2.go");
    let f3 = dir.join("certs3.go");
    fs::write(
        &f1,
        concat!(
            "// Copyright 2026 Example\n",
            "//go:build linux\n\n",
            "package certs\n\n",
            "// Root CA bundle.\n",
            "//go:embed certs/root.pem\n",
            "var githubRoot []byte\n\n",
            "// go:embed ignored/space.pem\n",
            "var plainVar []byte\n\n",
            "var (\n",
            "    //go:embed certs/a.pem\n",
            "    groupedA []byte\n",
            "    groupedB string\n",
            ")\n\n",
            "//go:embed gap.pem\n\n",
            "var gapVar []byte\n\n",
            "//go:embed detached.pem\n",
            "/* block comment breaks directive */\n",
            "var detachedVar []byte\n",
        ),
    )
    .unwrap();
    fs::write(
        &f2,
        concat!(
            "// Different copyright comment\n",
            "//go:build linux\n\n",
            "package certs\n\n",
            "// Updated doc comment.\n",
            "//go:embed certs/staging.pem\n",
            "var githubRoot []byte\n\n",
            "// go:embed changed/space.pem\n",
            "var plainVar []byte\n",
        ),
    )
    .unwrap();
    fs::write(
        &f3,
        concat!(
            "// Different copyright comment\n",
            "//go:build darwin\n\n",
            "package certs\n\n",
            "//go:embed certs/root.pem\n",
            "var githubRoot []byte\n",
        ),
    )
    .unwrap();
    (f1, f2, f3)
}

#[test]
fn test_go_compiler_directives_preserved_in_hash_and_snapshots() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let (f1, f2, f3) = write_go_directive_fixtures(dir.path());

    // Act
    let root1_body = extract_ok(&f1, "certs1.go", Some("githubRoot"), SliceKind::Body);
    let root2_body = extract_ok(&f2, "certs2.go", Some("githubRoot"), SliceKind::Body);
    let root1_sig = extract_ok(&f1, "certs1.go", Some("githubRoot"), SliceKind::Signature);
    let root2_sig = extract_ok(&f2, "certs2.go", Some("githubRoot"), SliceKind::Signature);
    let plain1 = extract_ok(&f1, "certs1.go", Some("plainVar"), SliceKind::Body);
    let plain2 = extract_ok(&f2, "certs2.go", Some("plainVar"), SliceKind::Body);
    let grp_a = extract_ok(&f1, "certs1.go", Some("groupedA"), SliceKind::Body);
    let grp_b = extract_ok(&f1, "certs1.go", Some("groupedB"), SliceKind::Body);
    let gap = extract_ok(&f1, "certs1.go", Some("gapVar"), SliceKind::Body);
    let detached = extract_ok(&f1, "certs1.go", Some("detachedVar"), SliceKind::Body);
    let file1 = extract_ok(&f1, "certs1.go", None, SliceKind::Body);
    let file3 = extract_ok(&f3, "certs3.go", None, SliceKind::Body);

    // Assert
    assert!(is_go_compiler_directive("//go:embed foo"));
    assert!(!is_go_compiler_directive("// go:embed foo"));
    assert_ne!(root1_body.sig, root2_body.sig);
    assert_ne!(root1_sig.sig, root2_sig.sig);
    assert_eq!(
        root1_body.snapshot.as_deref(),
        Some("//go:embed certs/root.pem\ngithubRoot []byte")
    );
    assert_eq!(
        root1_sig.snapshot.as_deref(),
        Some("//go:embed certs/root.pem\ngithubRoot []byte")
    );
    assert_eq!(plain1.sig, plain2.sig);
    assert_eq!(plain1.snapshot.as_deref(), Some("plainVar []byte"));
    assert_eq!(
        grp_a.snapshot.as_deref(),
        Some("//go:embed certs/a.pem\ngroupedA []byte")
    );
    assert_eq!(grp_b.snapshot.as_deref(), Some("groupedB string"));
    assert_eq!(
        gap.snapshot.as_deref(),
        Some("//go:embed gap.pem\ngapVar []byte")
    );
    assert_eq!(detached.snapshot.as_deref(), Some("detachedVar []byte"));
    assert!(
        file1
            .snapshot
            .as_deref()
            .unwrap()
            .starts_with("//go:build linux")
    );
    assert!(!file1.snapshot.as_deref().unwrap().contains("Copyright"));
    assert_ne!(file1.sig, file3.sig);
}

#[test]
fn test_body_snapshot_preserves_multiline_string_blank_lines_and_separates_glued_tokens() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let py_f = dir.path().join("multiline.py");
    let js_f = dir.path().join("inline.js");
    fs::write(
        &py_f,
        "def render():\n    # comment\n    return \"\"\"header\n\nfooter   \n\"\"\"\n",
    )
    .unwrap();
    fs::write(
        &js_f,
        "export function getVal(value) {\n  return/*note*/value;\n}\n",
    )
    .unwrap();

    // Act
    let py_body = extract_ok(&py_f, "multiline.py", Some("render"), SliceKind::Body);
    let js_body = extract_ok(&js_f, "inline.js", Some("getVal"), SliceKind::Body);

    // Assert
    let py_snap = py_body.snapshot.as_deref().unwrap();
    assert!(!py_snap.contains("# comment"));
    assert!(py_snap.contains("\"\"\"header\n\nfooter   \n\"\"\""));
    let js_snap = js_body.snapshot.as_deref().unwrap();
    assert!(js_snap.contains("return value;"), "got: {js_snap:?}");
    assert!(!js_snap.contains("returnvalue"));
}

#[test]
fn test_multi_comment_inline_token_glue_and_large_multicomment_body_rendering() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let glue_f = dir.path().join("glue.js");
    fs::write(
        &glue_f,
        concat!(
            "export function combine(β) {\n",
            "  const/*a*//*b*/x = β;\n",
            "  let/*a*/ /*b*/y = x;\n",
            "  return/*note1*//*note2*/y;\n",
            "}\n",
        ),
    )
    .unwrap();

    // Large file with 2,500 comments to exercise O(N) &str slicing without quadratic UTF-8 rescans.
    let mut large_src = String::with_capacity(200_000);
    large_src.push_str("export function big(v) {\n  let total = 0;\n");
    for i in 0..2_500usize {
        writeln!(
            large_src,
            "  // line comment {i} with unicode café\n  total += v/*c{i}*/;"
        )
        .unwrap();
    }
    large_src.push_str("  return/*tail1*//*tail2*/total;\n}\n");

    // Act
    let glue_body = extract_ok(&glue_f, "glue.js", Some("combine"), SliceKind::Body);
    let large_tree = parse_source(LanguageId::JavaScript, &large_src).unwrap();
    let large_rendered = extract_comment_stripped_text(
        large_tree.root_node(),
        &large_src,
        get_language_spec(LanguageId::JavaScript),
    );

    // Assert
    let glue_snap = glue_body.snapshot.as_deref().unwrap();
    assert!(glue_snap.contains("const x = β;"), "got: {glue_snap:?}");
    assert!(glue_snap.contains("let y = x;"), "got: {glue_snap:?}");
    assert!(glue_snap.contains("return y;"), "got: {glue_snap:?}");
    assert!(!glue_snap.contains("/*"));

    assert!(!large_rendered.contains("line comment"));
    assert!(!large_rendered.contains("/*"));
    assert!(large_rendered.contains("total += v;"));
    assert!(large_rendered.contains("return total;"));
    assert!(!large_rendered.contains("returntotal"));
}

#[test]
fn test_rust_doc_and_line_comments_preserve_indentation_and_line_breaks() {
    // Arrange: tree-sitter-rust `line_comment` nodes include their trailing `\n`/`\r\n`.
    let dir = TempDir::new().unwrap();
    let rs_lf = dir.path().join("documented.rs");
    let rs_crlf = dir.path().join("documented_crlf.rs");
    let src = concat!(
        "pub enum SliceKind {\n",
        "    /// First line.\n",
        "    ///\n",
        "    /// Second line.\n",
        "    Body,\n",
        "    /// Exists doc.\n",
        "    Exists,\n",
        "}\n",
        "\n",
        "pub fn compute(x: i32) -> i32 {\n",
        "    let a = x + 1; // trailing comment\n",
        "/* leading block */    let b = a * 2;\n",
        "    // standalone comment\n",
        "    b\n",
        "}\n",
    );
    fs::write(&rs_lf, src).unwrap();
    fs::write(&rs_crlf, src.replace('\n', "\r\n")).unwrap();

    // Act
    let enum_sig_lf = extract_ok(
        &rs_lf,
        "documented.rs",
        Some("SliceKind"),
        SliceKind::Signature,
    );
    let enum_body_lf = extract_ok(&rs_lf, "documented.rs", Some("SliceKind"), SliceKind::Body);
    let enum_sig_crlf = extract_ok(
        &rs_crlf,
        "documented_crlf.rs",
        Some("SliceKind"),
        SliceKind::Signature,
    );
    let fn_body_lf = extract_ok(&rs_lf, "documented.rs", Some("compute"), SliceKind::Body);
    let fn_body_crlf = extract_ok(
        &rs_crlf,
        "documented_crlf.rs",
        Some("compute"),
        SliceKind::Body,
    );

    // Assert
    let expected_enum = "pub enum SliceKind {\n    Body,\n    Exists,\n}";
    assert_eq!(enum_sig_lf.snapshot.as_deref(), Some(expected_enum));
    assert_eq!(enum_body_lf.snapshot.as_deref(), Some(expected_enum));
    assert_eq!(enum_sig_crlf.snapshot.as_deref(), Some(expected_enum));

    let expected_fn =
        "pub fn compute(x: i32) -> i32 {\n    let a = x + 1;\n    let b = a * 2;\n    b\n}";
    assert_eq!(fn_body_lf.snapshot.as_deref(), Some(expected_fn));
    assert_eq!(fn_body_crlf.snapshot.as_deref(), Some(expected_fn));
}

#[test]
fn test_go_const_iota_and_implicit_continuation_snapshots_in_body_and_signature() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let v1 = dir.path().join("consts_v1.go");
    let v2 = dir.path().join("consts_v2.go");
    fs::write(
        &v1,
        concat!(
            "package cfg\n",
            "const (\n",
            "    A = iota\n",
            "    B\n",
            ")\n",
            "const (\n",
            "    X = 42\n",
            "    Y\n",
            ")\n",
        ),
    )
    .unwrap();
    fs::write(
        &v2,
        concat!(
            "package cfg\n",
            "const (\n",
            "    A = iota\n",
            "    Inserted\n",
            "    B\n",
            ")\n",
            "const (\n",
            "    X = 99\n",
            "    Y\n",
            ")\n",
        ),
    )
    .unwrap();

    // Act
    let a_body = extract_ok(&v1, "consts_v1.go", Some("A"), SliceKind::Body);
    let a_sig = extract_ok(&v1, "consts_v1.go", Some("A"), SliceKind::Signature);
    let b_body_v1 = extract_ok(&v1, "consts_v1.go", Some("B"), SliceKind::Body);
    let b_body_v2 = extract_ok(&v2, "consts_v2.go", Some("B"), SliceKind::Body);
    let b_sig_v1 = extract_ok(&v1, "consts_v1.go", Some("B"), SliceKind::Signature);
    let b_sig_v2 = extract_ok(&v2, "consts_v2.go", Some("B"), SliceKind::Signature);

    let x_body_v1 = extract_ok(&v1, "consts_v1.go", Some("X"), SliceKind::Body);
    let x_sig_v1 = extract_ok(&v1, "consts_v1.go", Some("X"), SliceKind::Signature);
    let y_body_v1 = extract_ok(&v1, "consts_v1.go", Some("Y"), SliceKind::Body);
    let y_body_v2 = extract_ok(&v2, "consts_v2.go", Some("Y"), SliceKind::Body);
    let y_sig_v1 = extract_ok(&v1, "consts_v1.go", Some("Y"), SliceKind::Signature);
    let y_sig_v2 = extract_ok(&v2, "consts_v2.go", Some("Y"), SliceKind::Signature);

    // Assert: iota explicit + implicit continuations render in both (body) and (signature)
    assert_eq!(a_body.snapshot.as_deref(), Some("A = iota /* iota = 0 */"));
    assert_eq!(a_sig.snapshot.as_deref(), Some("A = iota /* iota = 0 */"));
    assert_eq!(
        b_body_v1.snapshot.as_deref(),
        Some("B /* = iota (iota = 1) */")
    );
    assert_eq!(
        b_body_v2.snapshot.as_deref(),
        Some("B /* = iota (iota = 2) */")
    );
    assert_eq!(
        b_sig_v1.snapshot.as_deref(),
        Some("B /* = iota (iota = 1) */")
    );
    assert_eq!(
        b_sig_v2.snapshot.as_deref(),
        Some("B /* = iota (iota = 2) */")
    );
    assert_ne!(b_body_v1.sig, b_body_v2.sig);
    assert_ne!(b_sig_v1.sig, b_sig_v2.sig);

    // Assert: non-iota implicit continuations render inherited RHS in both (body) and (signature)
    assert_eq!(x_body_v1.snapshot.as_deref(), Some("X = 42"));
    assert_eq!(x_sig_v1.snapshot.as_deref(), Some("X = 42"));
    assert_eq!(y_body_v1.snapshot.as_deref(), Some("Y /* = 42 */"));
    assert_eq!(y_body_v2.snapshot.as_deref(), Some("Y /* = 99 */"));
    assert_eq!(y_sig_v1.snapshot.as_deref(), Some("Y /* = 42 */"));
    assert_eq!(y_sig_v2.snapshot.as_deref(), Some("Y /* = 99 */"));
    assert_ne!(y_body_v1.sig, y_body_v2.sig);
    assert_ne!(y_sig_v1.sig, y_sig_v2.sig);
}

#[test]
fn test_snapshot_skip_range_walks_stay_bounded_past_max_ast_depth() {
    // Arrange: deeply nested Python expression beyond MAX_AST_DEPTH
    let depth = MAX_AST_DEPTH + 100;
    let src = format!(
        "def f():\n    # top comment\n    return {}1{}\n",
        "(".repeat(depth),
        ")".repeat(depth)
    );
    let tree = parse_source(LanguageId::Python, &src).unwrap();
    let spec = get_language_spec(LanguageId::Python);

    // Act
    let body = extract_comment_stripped_text(tree.root_node(), &src, spec);
    let sig = extract_node_signature(tree.root_node(), &src, spec);

    // Assert: completes cleanly and strips top-level comment/body without unbounded walk
    assert!(!body.contains("# top comment"));
    assert!(body.contains("def f():"));
    assert_eq!(sig, "def f():");
}

#[test]
fn test_python_snapshots_strip_valid_docstrings() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let valid_docstrings = [
        "\"doc\"",
        "\"\"\"doc\"\"\"",
        "r\"raw\"",
        "u\"uni\"",
        "R\"raw\"",
        "U\"uni\"",
        "\"a\" \"b\"",
        "r\"a\" \"b\"",
    ];

    for (idx, doc) in valid_docstrings.iter().enumerate() {
        let name = format!("doc_{idx}.py");
        let path = dir.path().join(&name);
        fs::write(
            &path,
            format!(
                "{doc}\nclass Box:\n    {doc}\n    x = 1\n\ndef work():\n    {doc}\n    return 1\n"
            ),
        )
        .unwrap();

        // Act
        let mod_body = extract_ok(&path, &name, None, SliceKind::Body);
        let cls_body = extract_ok(&path, &name, Some("Box"), SliceKind::Body);
        let cls_sig = extract_ok(&path, &name, Some("Box"), SliceKind::Signature);
        let fn_body = extract_ok(&path, &name, Some("work"), SliceKind::Body);

        // Assert
        assert_eq!(
            mod_body.snapshot.as_deref(),
            Some("class Box:\n    x = 1\n\ndef work():\n    return 1"),
            "module docstring {doc} should be stripped from snapshot"
        );
        assert_eq!(
            cls_body.snapshot.as_deref(),
            Some("class Box:\n    x = 1"),
            "class docstring {doc} should be stripped from body snapshot"
        );
        assert_eq!(
            cls_sig.snapshot.as_deref(),
            Some("class Box:\n    x = 1"),
            "class docstring {doc} should be stripped from signature snapshot"
        );
        assert_eq!(
            fn_body.snapshot.as_deref(),
            Some("def work():\n    return 1"),
            "function docstring {doc} should be stripped from snapshot"
        );
    }
}

#[test]
fn test_python_snapshots_preserve_non_docstring_fstrings_bytes_tstrings() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let preserved_exprs = [
        "f\"{charge_card()}\"",
        "f\"static\"",
        "F\"upper\"",
        "fr\"rawf\"",
        "b\"bytes\"",
        "B\"BYTES\"",
        "rb\"rawb\"",
        "br\"rawb\"",
        "t\"tmpl\"",
        "\"doc\" f\"{x()}\"",
        "\"doc\" b\"bytes\"",
    ];

    for (idx, expr) in preserved_exprs.iter().enumerate() {
        let name = format!("keep_{idx}.py");
        let path = dir.path().join(&name);
        fs::write(
            &path,
            format!(
                "{expr}\nclass Box:\n    {expr}\n    x = 1\n\ndef work():\n    {expr}\n    return 1\n"
            ),
        )
        .unwrap();

        // Act
        let mod_body = extract_ok(&path, &name, None, SliceKind::Body);
        let cls_body = extract_ok(&path, &name, Some("Box"), SliceKind::Body);
        let cls_sig = extract_ok(&path, &name, Some("Box"), SliceKind::Signature);
        let fn_body = extract_ok(&path, &name, Some("work"), SliceKind::Body);

        // Assert
        let expected_mod = format!(
            "{expr}\nclass Box:\n    {expr}\n    x = 1\n\ndef work():\n    {expr}\n    return 1"
        );
        let expected_cls = format!("class Box:\n    {expr}\n    x = 1");
        let expected_fn = format!("def work():\n    {expr}\n    return 1");
        assert_eq!(mod_body.snapshot.as_deref(), Some(expected_mod.as_str()));
        assert_eq!(cls_body.snapshot.as_deref(), Some(expected_cls.as_str()));
        assert_eq!(cls_sig.snapshot.as_deref(), Some(expected_cls.as_str()));
        assert_eq!(fn_body.snapshot.as_deref(), Some(expected_fn.as_str()));
    }
}

#[test]
fn test_value_snapshot_strips_comments_and_go_struct_signature_normalizes_gofmt_alignment() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let go_old = dir.path().join("metrics_old.go");
    let go_new = dir.path().join("metrics_new.go");
    let ts_type = dir.path().join("extra.ts");
    fs::write(
        &go_old,
        concat!(
            "package api\n",
            "type Metrics struct {\n",
            "\tTotalDuration   int64 `json:\"total_duration,  omitempty\"`\n",
            "\tLoadDuration    int64 `json:\"load_duration,omitempty\"`\n",
            "}\n",
            "var Path = func() string {\n",
            "\t// build paths for development\n",
            "\treturn \"/lib\"\n",
            "}()\n",
        ),
    )
    .unwrap();
    fs::write(
        &go_new,
        concat!(
            "package api\n",
            "type Metrics struct {\n",
            "\tTotalDuration         int64 `json:\"total_duration,  omitempty\"`\n",
            "\tLoadDuration          int64 `json:\"load_duration,omitempty\"`\n",
            "\tPromptEvalCachedCount *int  `json:\"prompt_eval_cached_count,omitempty\"`\n",
            "}\n",
        ),
    )
    .unwrap();
    fs::write(
        &ts_type,
        "export type Extra = {\n  /** JSDoc comment */\n  signal: AbortSignal;\n};\n",
    )
    .unwrap();

    // Act
    let m_old = extract_ok(
        &go_old,
        "metrics_old.go",
        Some("Metrics"),
        SliceKind::Signature,
    );
    let m_new = extract_ok(
        &go_new,
        "metrics_new.go",
        Some("Metrics"),
        SliceKind::Signature,
    );
    let path_val = extract_ok(&go_old, "metrics_old.go", Some("Path"), SliceKind::Value);
    let ts_val = extract_ok(&ts_type, "extra.ts", Some("Extra"), SliceKind::Value);

    // Assert: gofmt alignment produces identical unchanged lines while preserving spaces inside backtick tags
    let old_lines: Vec<&str> = m_old.snapshot.as_deref().unwrap().lines().collect();
    let new_lines: Vec<&str> = m_new.snapshot.as_deref().unwrap().lines().collect();
    assert_eq!(old_lines[1], new_lines[1]);
    assert_eq!(old_lines[2], new_lines[2]);
    assert!(old_lines[1].contains("`json:\"total_duration,  omitempty\"`"));
    assert!(
        !path_val
            .snapshot
            .as_deref()
            .unwrap()
            .contains("build paths")
    );
    assert!(
        !ts_val
            .snapshot
            .as_deref()
            .unwrap()
            .contains("JSDoc comment")
    );
}
