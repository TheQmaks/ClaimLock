use std::fs;
use std::time::Instant;

use tempfile::TempDir;

use crate::scanner::{ScanResult, scan_repo_with_limit};

fn targets(res: &ScanResult) -> Vec<String> {
    res.directives
        .iter()
        .map(crate::models::Directive::target)
        .collect()
}

#[test]
fn test_generic_strings_pass42_h21_toml_and_yaml_multiline_and_block_scalars() {
    // Arrange (Pass 42 #21 / H21 items 1, 4, 6)
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("cfg.toml"),
        concat!(
            "multi_basic = \"\"\"\n",
            "# claimlock: fake_toml_basic.txt (exists)\n",
            "\"\"\"\n",
            "multi_lit = '''\n",
            "# claimlock: fake_toml_lit.txt (exists)\n",
            "'''\n",
            "port = 8080# claimlock: real_toml_tight.txt (exists)\n",
            "note = \"ok\"# claimlock: real_toml_quote.txt (exists)\n",
        ),
    )
    .unwrap();
    fs::write(
        dir.path().join("cfg.yaml"),
        concat!(
            "dq: \"line1\n",
            "# claimlock: fake_yaml_dq.txt (exists)\n",
            "line2\"\n",
            "sq: 'it''s\n",
            "# claimlock: fake_yaml_sq.txt (exists)\n",
            "still_sq'\n",
            "script: |\n",
            "  # claimlock: fake_yaml_pipe.txt (exists)\n",
            "  echo ok\n",
            "folded: >2-\n",
            "    # claimlock: fake_yaml_folded.txt (exists)\n",
            "  # still >= 2 inside folded\n",
            "empty_block: |\n",
            "next_key: об'єкт # claimlock: real_yaml_ukr.txt (exists)\n",
            "items:\n",
            "  - |\n",
            "    # claimlock: fake_yaml_seq.txt (exists)\n",
            "  - after # claimlock: real_yaml_seq.txt (exists)\n",
        ),
    )
    .unwrap();

    // Act
    let toml_res = scan_repo_with_limit(dir.path(), &["cfg.toml".to_owned()], 1024 * 1024).unwrap();
    let yaml_res = scan_repo_with_limit(dir.path(), &["cfg.yaml".to_owned()], 1024 * 1024).unwrap();

    // Assert
    assert_eq!(
        targets(&toml_res),
        vec!["real_toml_tight.txt", "real_toml_quote.txt"]
    );
    assert_eq!(
        targets(&yaml_res),
        vec!["real_yaml_ukr.txt", "real_yaml_seq.txt"]
    );
}

#[test]
fn test_generic_strings_pass42_h21_sql_multiline_and_shell_heredocs() {
    // Arrange (Pass 42 #21 / H21 items 1, 3)
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("q.sql"),
        concat!(
            "SELECT 'hello\n",
            "-- claimlock: fake_sql_sq.txt (exists)\n",
            "''-- still inside''\n",
            "' AS a;\n",
            "SELECT N'-- claimlock: fake_sql_n.txt (exists)' AS b;\n",
            "-- claimlock: real_sql.txt (exists)\n",
        ),
    )
    .unwrap();
    fs::write(
        dir.path().join("run.sh"),
        concat!(
            "cat <<EOF # claimlock: real_sh_header.txt (exists)\n",
            "# claimlock: fake_sh_eof.txt (exists)\n",
            "EOF\n",
            "cat <<'END'\n",
            "# claimlock: fake_sh_sq_eof.txt (exists)\n",
            "END\n",
            "cat <<\"DQ\"\n",
            "# claimlock: fake_sh_dq_eof.txt (exists)\n",
            "DQ\n",
            "cat <<-TABEOF\n",
            "\t# claimlock: fake_sh_tab_eof.txt (exists)\n",
            "\tTABEOF\n",
            "cat <<-'SQTAB'\n",
            "\t# claimlock: fake_sh_sqtab_eof.txt (exists)\n",
            "\tSQTAB\n",
            "echo \\\" # claimlock: real_sh_esc_dq.txt (exists)\n",
            "echo \\' # claimlock: real_sh_esc_sq.txt (exists)\n",
            "echo \\\\\"in quote # fake\" # claimlock: real_sh_even_bs.txt (exists)\n",
            "x=$((1 << 2)) # claimlock: real_sh_shift.txt (exists)\n",
        ),
    )
    .unwrap();

    // Act
    let sql_res = scan_repo_with_limit(dir.path(), &["q.sql".to_owned()], 1024 * 1024).unwrap();
    let sh_res = scan_repo_with_limit(dir.path(), &["run.sh".to_owned()], 1024 * 1024).unwrap();

    // Assert
    assert_eq!(targets(&sql_res), vec!["real_sql.txt"]);
    assert_eq!(
        targets(&sh_res),
        vec![
            "real_sh_header.txt",
            "real_sh_esc_dq.txt",
            "real_sh_esc_sq.txt",
            "real_sh_even_bs.txt",
            "real_sh_shift.txt",
        ]
    );
}

#[test]
fn test_generic_strings_pass43_shell_arith_and_multiline_word_quotes() {
    // Arrange (Pass 43 #4, #10)
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("p43.sh"),
        concat!(
            // #4: standalone `(( ... << ... ))` arithmetic commands + nested parens + keyword prefix + multiline
            "(( x = 1 << 4 ))\n",
            "# claimlock: real_after_arith.txt (exists)\n",
            "(( (1 << 4) + (2 << 3) )) # claimlock: real_nested_arith.txt (exists)\n",
            "(( x = (1 << 4) )) && cat <<EOF\n",
            "# claimlock: fake_real_heredoc_after_arith.txt (exists)\n",
            "EOF\n",
            "# claimlock: real_after_heredoc.txt (exists)\n",
            "if (( x << 1 )); then\n",
            "# claimlock: real_if_arith.txt (exists)\n",
            "fi\n",
            "for((i=0; i<(1<<4); i++)); do\n",
            "# claimlock: real_for_arith.txt (exists)\n",
            "done\n",
            "((\n",
            "  y = 1 << 5\n",
            "))\n",
            "# claimlock: real_multiline_arith.txt (exists)\n",
            // #10: multi-line double/single quotes + word-adjacent single quotes + ANSI-C $'...' + escapes preserved
            "MSG=\"hello\n",
            "# claimlock: fake_dq_multi.txt (exists)\n",
            "world\" # claimlock: real_after_dq_multi.txt (exists)\n",
            "echo foo' # claimlock: fake_word_sq.txt (exists)'\n",
            "grep -E' # claimlock: fake_sq_multi.txt (exists)\n",
            "pattern' a.txt\n",
            "echo $'it\\'s\n",
            "# claimlock: fake_ansic.txt (exists)\n",
            "end' # claimlock: real_after_ansic.txt (exists)\n",
            "echo \\\" # claimlock: real_esc_dq.txt (exists)\n",
            "echo \\' # claimlock: real_esc_sq.txt (exists)\n",
            "echo foo\\'bar # claimlock: real_word_esc_sq.txt (exists)\n",
            "p='C:\\' # claimlock: real_sq_trailing_bs.txt (exists)\n",
        ),
    )
    .unwrap();

    // Act
    let res = scan_repo_with_limit(dir.path(), &["p43.sh".to_owned()], 1024 * 1024).unwrap();

    // Assert
    assert_eq!(res.errors, Vec::new());
    assert_eq!(
        targets(&res),
        vec![
            "real_after_arith.txt",
            "real_nested_arith.txt",
            "real_after_heredoc.txt",
            "real_if_arith.txt",
            "real_for_arith.txt",
            "real_multiline_arith.txt",
            "real_after_dq_multi.txt",
            "real_after_ansic.txt",
            "real_esc_dq.txt",
            "real_esc_sq.txt",
            "real_word_esc_sq.txt",
            "real_sq_trailing_bs.txt",
        ]
    );
}

#[test]
fn test_generic_strings_pass43_cpp_hex_digit_separators_and_yaml_anchored_block_scalars() {
    // Arrange (Pass 43 #6, #12)
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("sep.cpp"),
        concat!(
            "int x = 0xdead'beef; // claimlock: real_hex.txt (exists)\n",
            "int y = 0X1'A'f'0; /* claimlock: real_hex_block.txt (exists) */\n",
            "double hf = 0x1.a'bp+1'0; // claimlock: real_hex_float.txt (exists)\n",
            "int b = 0b1010'0101; // claimlock: real_bin.txt (exists)\n",
            "int d = 1'000'000; // claimlock: real_dec.txt (exists)\n",
            "double e = 1e1'0; // claimlock: real_exp.txt (exists)\n",
            "char8_t c0 = u8'0'; // claimlock: real_u8_digit.txt (exists)\n",
            "char8_t c1 = u8'a'; // claimlock: real_u8_hex.txt (exists)\n",
            "char8_t c2 = u8'\\''; // claimlock: real_u8_esc.txt (exists)\n",
            "wchar_t w = L'a'; char16_t u16 = u'b'; char32_t u32 = U'c'; // claimlock: real_char_lits.txt (exists)\n",
        ),
    )
    .unwrap();
    fs::write(
        dir.path().join("anchored.yaml"),
        concat!(
            "tpl: &tpl |\n",
            "  # claimlock: fake_anchor_pipe.txt (exists)\n",
            "  echo hi\n",
            "items:\n",
            "  - &anc1 |\n",
            "    # claimlock: fake_seq_anchor.txt (exists)\n",
            "  - after # claimlock: real_after_seq_anchor.txt (exists)\n",
            "k1: &anc2 !!str |\n",
            "  # claimlock: fake_anchor_tag.txt (exists)\n",
            "k2: !!str &anc3 >2-\n",
            "  # claimlock: fake_tag_anchor.txt (exists)\n",
            "hdr: &hdr_anc | # claimlock: real_header_comment.txt (exists)\n",
            "  # claimlock: fake_under_hdr.txt (exists)\n",
            "plain: &plain_anc value # claimlock: real_plain_anchor.txt (exists)\n",
        ),
    )
    .unwrap();

    // Act
    let cpp_res = scan_repo_with_limit(dir.path(), &["sep.cpp".to_owned()], 1024 * 1024).unwrap();
    let yaml_res =
        scan_repo_with_limit(dir.path(), &["anchored.yaml".to_owned()], 1024 * 1024).unwrap();

    // Assert
    assert_eq!(cpp_res.errors, Vec::new());
    assert_eq!(
        targets(&cpp_res),
        vec![
            "real_hex.txt",
            "real_hex_block.txt",
            "real_hex_float.txt",
            "real_bin.txt",
            "real_dec.txt",
            "real_exp.txt",
            "real_u8_digit.txt",
            "real_u8_hex.txt",
            "real_u8_esc.txt",
            "real_char_lits.txt",
        ]
    );
    assert_eq!(yaml_res.errors, Vec::new());
    assert_eq!(
        targets(&yaml_res),
        vec![
            "real_after_seq_anchor.txt",
            "real_header_comment.txt",
            "real_plain_anchor.txt",
        ]
    );
}

#[test]
fn test_generic_strings_pass43_raw_triple_quoted_strings_kotlin_csharp_scala() {
    // Arrange (Pass 43 #11 raw `"""` without backslash escaping)
    let dir = TempDir::new().unwrap();
    let cases = [
        (
            "app.kt",
            "val s = \"\"\"\n// claimlock: fake_kt_line.txt (exists)\n/* claimlock: fake_kt_block.txt (exists) */\npath\\end\\\"\"\"\nval empty = \"\"\"\"\"\" // claimlock: real_kt.txt (exists)\n",
            "real_kt.txt",
        ),
        (
            "App.cs",
            "var s = \"\"\"\n// claimlock: fake_cs_line.txt (exists)\n/* claimlock: fake_cs_block.txt (exists) */\nC:\\dir\\\"\"\"\nvar s4 = \"\"\"\"\n// claimlock: fake_cs_4q.txt (exists)\n\"\"\"\"; // claimlock: real_cs.txt (exists)\n",
            "real_cs.txt",
        ),
        (
            "App.scala",
            "val s = \"\"\"\n// claimlock: fake_scala.txt (exists)\npath\\\"\"\"\n// claimlock: real_scala.txt (exists)\n",
            "real_scala.txt",
        ),
    ];
    for (name, content, expected) in cases {
        fs::write(dir.path().join(name), content).unwrap();
        let res = scan_repo_with_limit(dir.path(), &[name.to_owned()], 1024 * 1024).unwrap();
        assert_eq!(res.errors, Vec::new(), "{name}");
        assert_eq!(targets(&res), vec![expected], "{name}");
    }
}

#[test]
fn test_generic_strings_pass43_escaped_triple_quoted_strings_swift_groovy_dart_elixir_julia() {
    // Arrange (Pass 43 #11 backslash-escaped `"""`/`'''` and Dart `r"""`/`r'''`)
    let dir = TempDir::new().unwrap();
    let cases = [
        (
            "App.swift",
            "let s = \"\"\"\nescaped \\\"\\\"\\\" still inside\n/* claimlock: fake_swift.txt (exists) */\n// claimlock: fake_swift_line.txt (exists)\n\"\"\"\n// claimlock: real_swift.txt (exists)\n",
            "real_swift.txt",
        ),
        (
            "build.groovy",
            "def a = \"\"\"\n\\\"\\\"\\\" still inside\n// claimlock: fake_groovy_dq.txt (exists)\n\"\"\"\ndef b = '''\n/* claimlock: fake_groovy_sq.txt (exists) */\n'''\n// claimlock: real_groovy.txt (exists)\n",
            "real_groovy.txt",
        ),
        (
            "Jenkinsfile",
            "def s = \"\"\"\n// claimlock: fake_jenkins.txt (exists)\n\"\"\"\n// claimlock: real_jenkins.txt (exists)\n",
            "real_jenkins.txt",
        ),
        (
            "main.dart",
            "final a = \"\"\"\n// claimlock: fake_dart_dq.txt (exists)\n\"\"\";\nfinal b = r\"\"\"\n// claimlock: fake_dart_raw.txt (exists)\nC:\\\"\"\";\nfinal c = r'''\n// claimlock: fake_dart_raw_sq.txt (exists)\nC:\\''';\n// claimlock: real_dart.txt (exists)\n",
            "real_dart.txt",
        ),
        (
            "mod.ex",
            "@doc \"\"\"\n# claimlock: fake_ex_dq.txt (exists)\n\"\"\"\nx = '''\n# claimlock: fake_ex_sq.txt (exists)\n'''\n# claimlock: real_ex.txt (exists)\n",
            "real_ex.txt",
        ),
        (
            "calc.jl",
            "s = \"\"\"\n# claimlock: fake_jl.txt (exists)\n\"\"\"\n# claimlock: real_jl.txt (exists)\n",
            "real_jl.txt",
        ),
    ];
    for (name, content, expected) in cases {
        fs::write(dir.path().join(name), content).unwrap();
        let res = scan_repo_with_limit(dir.path(), &[name.to_owned()], 1024 * 1024).unwrap();
        assert_eq!(res.errors, Vec::new(), "{name}");
        assert_eq!(targets(&res), vec![expected], "{name}");
    }
}

#[test]
fn test_generic_strings_pass44_perf_cpp_digit_sep_and_nested_block_comments() {
    // Arrange (Pass 44 #1 & #3): O(N) performance regression tests
    let dir = TempDir::new().unwrap();
    let dec_line = format!(
        "int a = {}1; // claimlock: real_dec_perf.txt (exists)\n",
        "1'".repeat(20_000)
    );
    let hex_line = format!(
        "int b = 0x{}a; // claimlock: real_hex_perf.txt (exists)\n",
        "a'".repeat(60_000)
    );
    let kt_nested = format!(
        "{}// claimlock: fake_inside_kt.txt (exists)\n",
        "/* ".repeat(80_000)
    );
    fs::write(dir.path().join("dec.cpp"), &dec_line).unwrap();
    fs::write(dir.path().join("hex.cpp"), &hex_line).unwrap();
    fs::write(dir.path().join("nested.kt"), &kt_nested).unwrap();

    // Act
    let t0 = Instant::now();
    let dec_res = scan_repo_with_limit(dir.path(), &["dec.cpp".to_owned()], 1024 * 1024).unwrap();
    let hex_res = scan_repo_with_limit(dir.path(), &["hex.cpp".to_owned()], 1024 * 1024).unwrap();
    let kt_res = scan_repo_with_limit(dir.path(), &["nested.kt".to_owned()], 1024 * 1024).unwrap();
    let elapsed = t0.elapsed();

    // Assert
    assert_eq!(dec_res.errors, Vec::new());
    assert_eq!(targets(&dec_res), vec!["real_dec_perf.txt"]);
    assert_eq!(hex_res.errors, Vec::new());
    assert_eq!(targets(&hex_res), vec!["real_hex_perf.txt"]);
    assert_eq!(kt_res.errors, Vec::new());
    assert_eq!(targets(&kt_res), Vec::<String>::new());
    assert!(
        elapsed.as_millis() < 1000,
        "expected linear O(N) scanning for Pass 44 #1/#3, took {elapsed:?}"
    );
}

#[test]
fn test_generic_strings_pass44_shell_arith_and_ansic_heredoc() {
    // Arrange (Pass 44 #15 & #16)
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("p44.sh"),
        concat!(
            "if true; then((1<<2)); fi\n",
            "# claimlock: real_then_arith.txt (exists)\n",
            "while false; do((1<<2)); done\n",
            "# claimlock: real_do_arith.txt (exists)\n",
            "if false; then :; else((1<<2)); fi\n",
            "# claimlock: real_else_arith.txt (exists)\n",
            "case $x in a)((1<<2));; esac\n",
            "# claimlock: real_case_arith.txt (exists)\n",
            "cat <<$'EOF'\n",
            "# claimlock: fake_ansic_heredoc.txt (exists)\n",
            "EOF\n",
            "# claimlock: real_after_ansic_heredoc.txt (exists)\n",
            "cat <<-$'TAB_END'\n",
            "\t# claimlock: fake_ansic_tab_heredoc.txt (exists)\n",
            "\tTAB_END\n",
            "# claimlock: real_after_ansic_tab_heredoc.txt (exists)\n",
            "cat <<$'E\\'F'\n",
            "# claimlock: fake_ansic_esc_heredoc.txt (exists)\n",
            "E'F\n",
            "# claimlock: real_after_ansic_esc_heredoc.txt (exists)\n",
        ),
    )
    .unwrap();

    // Act
    let res = scan_repo_with_limit(dir.path(), &["p44.sh".to_owned()], 1024 * 1024).unwrap();

    // Assert
    assert_eq!(res.errors, Vec::new());
    assert_eq!(
        targets(&res),
        vec![
            "real_then_arith.txt",
            "real_do_arith.txt",
            "real_else_arith.txt",
            "real_case_arith.txt",
            "real_after_ansic_heredoc.txt",
            "real_after_ansic_tab_heredoc.txt",
            "real_after_ansic_esc_heredoc.txt",
        ]
    );
}

#[test]
fn test_generic_strings_pass44_yaml_seq_indent_quotes_explicit_keys_and_multiline_props() {
    // Arrange (Pass 44 #17 & #18): also verify each YAML document parses under serde_yaml_ng.
    let dir = TempDir::new().unwrap();
    let seq_indent_yaml = concat!(
        "- &anc a: |2\n",
        "    # claimlock: fake_seq_anc_key.txt (exists)\n",
        "  # claimlock: real_after_seq_anc_key.txt (exists)\n",
        "  b: 1\n",
        "- !str c: |2\n",
        "    # claimlock: fake_seq_tag_key.txt (exists)\n",
        "  # claimlock: real_after_seq_tag_key.txt (exists)\n",
        "  d: 2\n",
        "- &anc2 |2\n",
        "  # claimlock: fake_seq_direct_anc.txt (exists)\n",
        "- next # claimlock: real_after_seq_direct.txt (exists)\n",
    );
    let desyncs_yaml = concat!(
        // 18.1: mid-plain-scalar quotes do not open quotes; value/key-start quotes do.
        "msg1: hello \"world # claimlock: real_mid_dq.txt (exists)\n",
        "msg2: hello 'world # claimlock: real_mid_sq.txt (exists)\n",
        "msg3: foo - \"bar # claimlock: real_mid_dash_dq.txt (exists)\n",
        "msg4: a, \"b # claimlock: real_mid_comma_dq.txt (exists)\n",
        "q1: &qanc \"# claimlock: fake_anc_dq.txt (exists)\" # claimlock: real_after_anc_dq.txt (exists)\n",
        "q2: !!str '# claimlock: fake_tag_sq.txt (exists)' # claimlock: real_after_tag_sq.txt (exists)\n",
        "flow: [a, \"# claimlock: fake_flow_dq.txt (exists)\", {k: '# claimlock: fake_flow_sq.txt (exists)'}] # claimlock: real_after_flow.txt (exists)\n",
        // 18.2: explicit-key block scalars
        "? |\n",
        "  # claimlock: fake_exp_key_pipe.txt (exists)\n",
        "  key1\n",
        ": val1 # claimlock: real_after_exp_key_pipe.txt (exists)\n",
        "? &exp_anc >\n",
        "  # claimlock: fake_exp_key_anc.txt (exists)\n",
        "  key2\n",
        ": val2 # claimlock: real_after_exp_key_anc.txt (exists)\n",
        // 18.3: multiline property headers
        "m1: &m1_anc\n",
        "  |\n",
        "  # claimlock: fake_multiline_anc.txt (exists)\n",
        "m2: !!str\n",
        "  # claimlock: real_between_prop_and_pipe.txt (exists)\n",
        "  |\n",
        "  # claimlock: fake_multiline_tag.txt (exists)\n",
        "after: ok # claimlock: real_after_multiline_props.txt (exists)\n",
    );
    assert!(serde_yaml_ng::from_str::<serde_yaml_ng::Value>(seq_indent_yaml).is_ok());
    assert!(serde_yaml_ng::from_str::<serde_yaml_ng::Value>(desyncs_yaml).is_ok());

    fs::write(dir.path().join("seq_indent.yaml"), seq_indent_yaml).unwrap();
    fs::write(dir.path().join("desyncs.yaml"), desyncs_yaml).unwrap();

    // Act
    let seq_res =
        scan_repo_with_limit(dir.path(), &["seq_indent.yaml".to_owned()], 1024 * 1024).unwrap();
    let desync_res =
        scan_repo_with_limit(dir.path(), &["desyncs.yaml".to_owned()], 1024 * 1024).unwrap();

    // Assert
    assert_eq!(seq_res.errors, Vec::new());
    assert_eq!(
        targets(&seq_res),
        vec![
            "real_after_seq_anc_key.txt",
            "real_after_seq_tag_key.txt",
            "real_after_seq_direct.txt",
        ]
    );
    assert_eq!(desync_res.errors, Vec::new());
    assert_eq!(
        targets(&desync_res),
        vec![
            "real_mid_dq.txt",
            "real_mid_sq.txt",
            "real_mid_dash_dq.txt",
            "real_mid_comma_dq.txt",
            "real_after_anc_dq.txt",
            "real_after_tag_sq.txt",
            "real_after_flow.txt",
            "real_after_exp_key_pipe.txt",
            "real_after_exp_key_anc.txt",
            "real_between_prop_and_pipe.txt",
            "real_after_multiline_props.txt",
        ]
    );
}

#[test]
fn test_generic_strings_pass44_dotenv_multiline() {
    // Arrange (Pass 44 #19)
    let dir = TempDir::new().unwrap();
    let env_content = concat!(
        "KEY=\"line1\n",
        "# claimlock: fake_env_dq.md (exists)\n",
        "escaped \\\" still inside\n",
        "line2\" # claimlock: real_after_env_dq.md (exists)\n",
        "RAW='line1\n",
        "# claimlock: fake_env_sq.md (exists)\n",
        "C:\\' # claimlock: real_after_env_sq.md (exists)\n",
        "UNQ=hello \"world # claimlock: real_env_unq_dq.md (exists)\n",
        "UNQ2=don't # claimlock: real_env_unq_sq.md (exists)\n",
    );
    for env_name in [".env", ".env.local", "service.env"] {
        fs::write(dir.path().join(env_name), env_content).unwrap();
    }

    // Act & Assert
    for env_name in [".env", ".env.local", "service.env"] {
        let res = scan_repo_with_limit(dir.path(), &[env_name.to_owned()], 1024 * 1024).unwrap();
        assert_eq!(res.errors, Vec::new(), "{env_name}");
        assert_eq!(
            targets(&res),
            vec![
                "real_after_env_dq.md",
                "real_after_env_sq.md",
                "real_env_unq_dq.md",
                "real_env_unq_sq.md",
            ],
            "{env_name}"
        );
    }
}

#[test]
fn test_generic_strings_pass44_cpp_and_swift_raw_strings() {
    // Arrange (Pass 44 #21)
    let dir = TempDir::new().unwrap();
    let cpp_content = concat!(
        "const char* a = R\"(\n",
        "// claimlock: fake_cpp_raw_empty.txt (exists)\n",
        "/* claimlock: fake_cpp_raw_block.txt (exists) */\n",
        "trailing\\\\\n",
        ")\"; // claimlock: real_after_cpp_raw_empty.txt (exists)\n",
        "const char* b = u8R\"delim(\n",
        ")\" still inside\n",
        "// claimlock: fake_cpp_raw_delim.txt (exists)\n",
        ")delim\"; // claimlock: real_after_cpp_raw_delim.txt (exists)\n",
        "const wchar_t* c = LR\"d(// claimlock: fake_cpp_lr.txt (exists))d\"; // claimlock: real_after_cpp_lr.txt (exists)\n",
    );
    for cpp_name in ["raw.cpp", "raw.hxx", "raw.h"] {
        fs::write(dir.path().join(cpp_name), cpp_content).unwrap();
    }

    fs::write(
        dir.path().join("raw.swift"),
        concat!(
            "let a = #\"// claimlock: fake_swift_raw1.txt (exists)\"# // claimlock: real_swift_1.txt (exists)\n",
            "let b = ##\"has \"# and // claimlock: fake_swift_raw2.txt (exists)\"## // claimlock: real_swift_2.txt (exists)\n",
            "let c = #\"C:\\\"# // claimlock: real_swift_3.txt (exists)\n",
            "let d = #\"esc \\#\"# // claimlock: fake_swift_esc.txt (exists)\"# // claimlock: real_swift_4.txt (exists)\n",
            "let e = #\"\"\"\n",
            "\"\"\" still inside\n",
            "// claimlock: fake_swift_triple1.txt (exists)\n",
            "/* claimlock: fake_swift_triple_blk.txt (exists) */\n",
            "\"\"\"# // claimlock: real_swift_5.txt (exists)\n",
            "let f = ##\"\"\"\n",
            "\"\"\"# still inside\n",
            "// claimlock: fake_swift_triple2.txt (exists)\n",
            "\"\"\"## // claimlock: real_swift_6.txt (exists)\n",
            "#if DEBUG\n",
            "// claimlock: real_swift_7.txt (exists)\n",
            "#endif\n",
        ),
    )
    .unwrap();

    // Act & Assert
    for cpp_name in ["raw.cpp", "raw.hxx", "raw.h"] {
        let res = scan_repo_with_limit(dir.path(), &[cpp_name.to_owned()], 1024 * 1024).unwrap();
        assert_eq!(res.errors, Vec::new(), "{cpp_name}");
        assert_eq!(
            targets(&res),
            vec![
                "real_after_cpp_raw_empty.txt",
                "real_after_cpp_raw_delim.txt",
                "real_after_cpp_lr.txt",
            ],
            "{cpp_name}"
        );
    }

    let swift_res =
        scan_repo_with_limit(dir.path(), &["raw.swift".to_owned()], 1024 * 1024).unwrap();
    assert_eq!(swift_res.errors, Vec::new());
    assert_eq!(
        targets(&swift_res),
        vec![
            "real_swift_1.txt",
            "real_swift_2.txt",
            "real_swift_3.txt",
            "real_swift_4.txt",
            "real_swift_5.txt",
            "real_swift_6.txt",
            "real_swift_7.txt",
        ]
    );
}

#[test]
fn test_generic_strings_pass45_c_preprocessor_url_perf_linear() {
    // Arrange (#3): 20k leading spaces + `#define` + 20k `http://x` must scan in O(N) time.
    let dir = TempDir::new().unwrap();
    let line = format!(
        "{}#define URLS {}// claimlock: real_c_pp_perf.txt (exists)\n",
        " ".repeat(20_000),
        "http://x ".repeat(20_000)
    );
    let mut lex = super::GenericScanState::new();
    let syn = crate::scanner::syntax_table::generic_comment_syntax_for_path("macro.c");
    let raw_line = line.trim_end_matches('\n');
    let raw_bytes = raw_line.as_bytes();

    // Act: measure precomputed-flag comment checks (<10ms) and full line/file scan (strictly O(N)).
    let t_checks = Instant::now();
    let is_pp = crate::scanner::multiline_scan::is_c_preprocessor_line(raw_bytes);
    assert!(is_pp);
    let mut suppressed = 0usize;
    let mut pos = 20_013usize; // start of first `http://x`
    while pos + 7 < raw_bytes.len() && raw_bytes[pos..].starts_with(b"http://x ") {
        assert!(
            !crate::scanner::multiline_scan::is_generic_line_comment_start(
                raw_bytes,
                pos + 5,
                syn,
                is_pp,
                false,
            )
        );
        suppressed += 1;
        pos += 9;
    }
    let checks_elapsed = t_checks.elapsed();

    let t_line = Instant::now();
    let (_, segs) = lex.extract_line_segments(raw_line, syn);
    let line_elapsed = t_line.elapsed();

    fs::write(dir.path().join("macro.c"), &line).unwrap();
    let res = scan_repo_with_limit(dir.path(), &["macro.c".to_owned()], 1024 * 1024).unwrap();

    // Assert
    assert_eq!(suppressed, 20_000);
    assert_eq!(segs.len(), 1);
    assert_eq!(res.errors, Vec::new());
    assert_eq!(targets(&res), vec!["real_c_pp_perf.txt"]);
    assert!(
        checks_elapsed.as_millis() < 10,
        "expected O(N) C preprocessor URL checks (<10ms), took {checks_elapsed:?}"
    );
    assert!(
        line_elapsed.as_millis() < 250,
        "expected O(N) C preprocessor line scan (<250ms), took {line_elapsed:?}"
    );
}

#[test]
fn test_generic_strings_pass45_yaml_flow_colon_and_block_scalars() {
    // Arrange (#8, #9 YAML `;#`, #31a/b/c): verify all valid YAML docs with serde_yaml_ng.
    let dir = TempDir::new().unwrap();
    let flow_and_semi_yaml = concat!(
        // #8: flow plain scalar `:'` / `:"` must not open phantom quote; JSON-like keys still do.
        "items: [a:'b]\n",
        "# claimlock: real_flow_sq.txt (exists)\n",
        "items2: [a:\"b]\n",
        "# claimlock: real_flow_dq.txt (exists)\n",
        "j1: {\"k\":\"# claimlock: fake_json_dq.txt (exists)\"} # claimlock: real_json_dq.txt (exists)\n",
        "j2: {'k':'# claimlock: fake_json_sq.txt (exists)'} # claimlock: real_json_sq.txt (exists)\n",
        "j3: {[1]:\"# claimlock: fake_json_seq_key.txt (exists)\"} # claimlock: real_json_seq_key.txt (exists)\n",
        "j4: {{a: 1}:'# claimlock: fake_json_map_key.txt (exists)'} # claimlock: real_json_map_key.txt (exists)\n",
        "j5: {\"k\" :\"# claimlock: fake_json_ws_colon.txt (exists)\"} # claimlock: real_json_ws_colon.txt (exists)\n",
        // #9: `;#` in YAML plain key/scalar is NOT a comment
        "val;# claimlock: fake_yaml_semi.txt (exists)\n",
        // #31a: flow-collection keys before block scalars
        "{a: b}: |\n",
        "  # claimlock: fake_flow_map_block.txt (exists)\n",
        "next1: 1 # claimlock: real_after_flow_map_block.txt (exists)\n",
        "[1, {x: \"y: z\"}]: |\n",
        "  # claimlock: fake_flow_seq_block.txt (exists)\n",
        "next2: 2 # claimlock: real_after_flow_seq_block.txt (exists)\n",
        "{don't: 1}: >\n",
        "  # claimlock: fake_flow_apos_block.txt (exists)\n",
        "next3: 3 # claimlock: real_after_flow_apos_block.txt (exists)\n",
        // #31b: U+00A0 is non-blank content (sets block_indent=2); ASCII spaces-only stays blank
        "nbsp: |\n",
        "  \u{00A0}\n",
        "    deeper\n",
        "  # claimlock: fake_after_nbsp.txt (exists)\n",
        "after_nbsp: 1 # claimlock: real_after_nbsp.txt (exists)\n",
        "sp_blank: |\n",
        "  \n",
        "    deeper\n",
        "  # claimlock: real_after_sp_blank.txt (exists)\n",
        "after_sp_blank: 1\n",
    );
    let indented_root_yaml = "  |\n  # claimlock: fake_indented_root.txt (exists)\n";
    let doc_marker_root_yaml = concat!(
        "---\n",
        "  |\n",
        "  # claimlock: fake_doc_root.txt (exists)\n",
        "...\n",
        "# claimlock: real_after_doc_root.txt (exists)\n",
    );
    serde_yaml_ng::from_str::<serde_yaml_ng::Value>(flow_and_semi_yaml).unwrap();
    serde_yaml_ng::from_str::<serde_yaml_ng::Value>(indented_root_yaml).unwrap();
    serde_yaml_ng::from_str::<serde_yaml_ng::Value>(doc_marker_root_yaml).unwrap();

    fs::write(dir.path().join("p45.yaml"), flow_and_semi_yaml).unwrap();
    fs::write(dir.path().join("root1.yaml"), indented_root_yaml).unwrap();
    fs::write(dir.path().join("root2.yaml"), doc_marker_root_yaml).unwrap();

    // Act
    let r1 = scan_repo_with_limit(dir.path(), &["p45.yaml".to_owned()], 1024 * 1024).unwrap();
    let r2 = scan_repo_with_limit(dir.path(), &["root1.yaml".to_owned()], 1024 * 1024).unwrap();
    let r3 = scan_repo_with_limit(dir.path(), &["root2.yaml".to_owned()], 1024 * 1024).unwrap();

    // Assert
    assert_eq!(r1.errors, Vec::new());
    assert_eq!(
        targets(&r1),
        vec![
            "real_flow_sq.txt",
            "real_flow_dq.txt",
            "real_json_dq.txt",
            "real_json_sq.txt",
            "real_json_seq_key.txt",
            "real_json_map_key.txt",
            "real_json_ws_colon.txt",
            "real_after_flow_map_block.txt",
            "real_after_flow_seq_block.txt",
            "real_after_flow_apos_block.txt",
            "real_after_nbsp.txt",
            "real_after_sp_blank.txt",
        ]
    );
    assert_eq!(r2.errors, Vec::new());
    assert_eq!(targets(&r2), Vec::<String>::new());
    assert_eq!(r3.errors, Vec::new());
    assert_eq!(targets(&r3), vec!["real_after_doc_root.txt"]);
}

#[test]
fn test_generic_strings_pass45_dotenv_and_makefile_semicolon_hash() {
    // Arrange (#9)
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join(".env"),
        concat!(
            "A=foo;# claimlock: fake_env_semi.txt (exists)\n",
            "B=\"bar\"# claimlock: real_env_dq_tight.txt (exists)\n",
            "C='baz'# claimlock: real_env_sq_tight.txt (exists)\n",
            "D=\"line1\n",
            "line2\"# claimlock: real_env_multi_tight.txt (exists)\n",
            "E=\"bar\"x# claimlock: fake_env_trailing.txt (exists)\n",
            "F=foo\"bar\"# claimlock: fake_env_unq_quote.txt (exists)\n",
        ),
    )
    .unwrap();
    fs::write(
        dir.path().join("Makefile"),
        "all:;# claimlock: real_make_semi.txt (exists)\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("rules.mk"),
        "build:;# claimlock: real_mk_semi.txt (exists)\n",
    )
    .unwrap();

    // Act & Assert
    let cases: &[(&str, &[&str])] = &[
        (
            ".env",
            &[
                "real_env_dq_tight.txt",
                "real_env_sq_tight.txt",
                "real_env_multi_tight.txt",
            ],
        ),
        ("Makefile", &["real_make_semi.txt"]),
        ("rules.mk", &["real_mk_semi.txt"]),
    ];
    for &(name, expected) in cases {
        let res = scan_repo_with_limit(dir.path(), &[name.to_owned()], 1024 * 1024).unwrap();
        assert_eq!(res.errors, Vec::new(), "{name}");
        assert_eq!(targets(&res), expected, "{name}");
    }
}

#[test]
fn test_generic_strings_pass45_dart_raw_and_adjacent_triple_quotes() {
    // Arrange (#10)
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("app.dart"),
        concat!(
            "final s1 = r'// claimlock: fake_dart_raw_sq.txt (exists)';\n",
            "final s2 = r'C:\\'; // claimlock: real_dart_raw_sq_bs.txt (exists)\n",
            "final s3 = r\"// claimlock: fake_dart_raw_dq.txt (exists)\";\n",
            "final s4 = r\"C:\\\"; // claimlock: real_dart_raw_dq_bs.txt (exists)\n",
            "final s5 = \"\"\"hello\"\"\"\"\"\"\n",
            "// claimlock: fake_dart_adj_triple_dq.txt (exists)\n",
            "\"\"\"; // claimlock: real_dart_adj_triple_dq.txt (exists)\n",
            "final s6 = r\"\"\"hello\"\"\"\"\"\"\n",
            "// claimlock: fake_dart_adj_raw_triple.txt (exists)\n",
            "\"\"\"; // claimlock: real_dart_adj_raw_triple.txt (exists)\n",
            "final s7 = '''hello''''''\n",
            "// claimlock: fake_dart_adj_triple_sq.txt (exists)\n",
            "'''; // claimlock: real_dart_adj_triple_sq.txt (exists)\n",
        ),
    )
    .unwrap();
    fs::write(
        dir.path().join("extra.toml"),
        concat!(
            "a = \"\"\"hello\"\"\"\" # claimlock: real_toml_4q.txt (exists)\n",
            "b = \"\"\"hello\"\"\"\"\" # claimlock: real_toml_5q.txt (exists)\n",
            "c = '''hello''''' # claimlock: real_toml_5sq.txt (exists)\n",
        ),
    )
    .unwrap();

    // Act & Assert
    let cases: &[(&str, &[&str])] = &[
        (
            "app.dart",
            &[
                "real_dart_raw_sq_bs.txt",
                "real_dart_raw_dq_bs.txt",
                "real_dart_adj_triple_dq.txt",
                "real_dart_adj_raw_triple.txt",
                "real_dart_adj_triple_sq.txt",
            ],
        ),
        (
            "extra.toml",
            &["real_toml_4q.txt", "real_toml_5q.txt", "real_toml_5sq.txt"],
        ),
    ];
    for &(name, expected) in cases {
        let res = scan_repo_with_limit(dir.path(), &[name.to_owned()], 1024 * 1024).unwrap();
        assert_eq!(res.errors, Vec::new(), "{name}");
        assert_eq!(targets(&res), expected, "{name}");
    }
}

#[test]
fn test_generic_strings_pass45_swift_interpolation_and_depth_cap() {
    // Arrange (#32)
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("interp.swift"),
        concat!(
            "let a = #\"a \\#(\"#\" + \"// claimlock: fake_swift_raw_interp.txt (exists)\")\"# // claimlock: real_swift_raw_interp.txt (exists)\n",
            "let b = \"hello \\(\"// claimlock: fake_swift_reg_interp.txt (exists)\")\" // claimlock: real_swift_reg_interp.txt (exists)\n",
            "let c = ##\"a \\#(not) \\##(\"##\" + \"// claimlock: fake_swift_2h.txt (exists)\")\"## // claimlock: real_swift_2h.txt (exists)\n",
            "let d = \"nested \\(f(1, \"mid \\(\"// claimlock: fake_swift_nested.txt (exists)\")\")) \" // claimlock: real_swift_nested.txt (exists)\n",
            "let e = \"\"\"\n",
            "\\(\n",
            "  \"// claimlock: fake_swift_triple_interp.txt (exists)\"\n",
            ")\n",
            "\"\"\" // claimlock: real_swift_triple_interp.txt (exists)\n",
            "let broken = \"unclosed\n",
            "// claimlock: real_after_swift_unclosed.txt (exists)\n",
        ),
    )
    .unwrap();
    let deep = format!(
        "let z = {}x{}\n// claimlock: real_after_deep.txt (exists)\n",
        "\"\\(".repeat(120),
        ")\"".repeat(120)
    );
    fs::write(dir.path().join("deep.swift"), &deep).unwrap();

    // Act & Assert
    let res = scan_repo_with_limit(dir.path(), &["interp.swift".to_owned()], 1024 * 1024).unwrap();
    assert_eq!(res.errors, Vec::new());
    assert_eq!(
        targets(&res),
        vec![
            "real_swift_raw_interp.txt",
            "real_swift_reg_interp.txt",
            "real_swift_2h.txt",
            "real_swift_nested.txt",
            "real_swift_triple_interp.txt",
            "real_after_swift_unclosed.txt",
        ]
    );
    let deep_res =
        scan_repo_with_limit(dir.path(), &["deep.swift".to_owned()], 1024 * 1024).unwrap();
    assert_eq!(deep_res.errors, Vec::new());
    assert_eq!(targets(&deep_res), vec!["real_after_deep.txt"]);
}

#[test]
fn test_generic_strings_pass45_c_splice_csharp_verbatim_and_sql_semi() {
    // Arrange (#33a, #33b, #33c)
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("splice.c"),
        concat!(
            "const char *s1 = \"hello \\\n",
            "// claimlock: fake_c_splice1.txt (exists) \\\n",
            "// claimlock: fake_c_splice2.txt (exists)\";\n",
            "// claimlock: real_after_c_splice.txt (exists)\n",
            "const char *s2 = \"even \\\\\n",
            "// claimlock: fake_inside_c_even_bs.txt (exists)\n",
            "const char *s3 = \"unclosed \\\n",
            "no trailing bs\n",
            "// claimlock: real_after_c_broken_splice.txt (exists)\n",
            "const char *s4 = \"close col0 \\\n",
            "\" // claimlock: real_after_c_col0_close.txt (exists)\n",
        ),
    )
    .unwrap();
    fs::write(
        dir.path().join("Verbatim.cs"),
        concat!(
            "var v1 = @\"line1\n",
            "// claimlock: fake_cs_verbatim.txt (exists)\n",
            "C:\\dir\\\"; // claimlock: real_cs_verbatim_bs.txt (exists)\n",
            "var v2 = @\"has \"\"// claimlock: fake_cs_doubled.txt (exists)\"\" inside\"; // claimlock: real_cs_doubled.txt (exists)\n",
            "var v3 = @\"\"\"// claimlock: fake_cs_verbatim_3q.txt (exists)\"\"\"; // claimlock: real_cs_verbatim_3q.txt (exists)\n",
            "var v4 = $@\"interp\n",
            "// claimlock: fake_cs_dollar_at.txt (exists)\n",
            "\"; // claimlock: real_cs_dollar_at.txt (exists)\n",
            "var v5 = @$\"interp2\n",
            "// claimlock: fake_cs_at_dollar.txt (exists)\n",
            "\"; // claimlock: real_cs_at_dollar.txt (exists)\n",
        ),
    )
    .unwrap();
    fs::write(
        dir.path().join("semi.sql"),
        concat!(
            "SELECT 1;-- claimlock: real_sql_semi.txt (exists)\n",
            "SELECT 2;--claimlock: real_sql_semi_tight.txt (exists)\n",
            "SELECT a--claimlock: real_sql_word.txt (exists)\n",
        ),
    )
    .unwrap();

    // Act & Assert
    let cases: &[(&str, &[&str])] = &[
        (
            "splice.c",
            &[
                "real_after_c_splice.txt",
                "real_after_c_broken_splice.txt",
                "real_after_c_col0_close.txt",
            ],
        ),
        (
            "Verbatim.cs",
            &[
                "real_cs_verbatim_bs.txt",
                "real_cs_doubled.txt",
                "real_cs_verbatim_3q.txt",
                "real_cs_dollar_at.txt",
                "real_cs_at_dollar.txt",
            ],
        ),
        (
            "semi.sql",
            &[
                "real_sql_semi.txt",
                "real_sql_semi_tight.txt",
                "real_sql_word.txt",
            ],
        ),
    ];
    for &(name, expected) in cases {
        let res = scan_repo_with_limit(dir.path(), &[name.to_owned()], 1024 * 1024).unwrap();
        assert_eq!(res.errors, Vec::new(), "{name}");
        assert_eq!(targets(&res), expected, "{name}");
    }
}

#[test]
fn test_generic_strings_pass46_yaml_plain_scalar_continuations_verified_with_serde_yaml() {
    // Arrange (#13): multi-line YAML plain scalar continuations starting with `"` or `'`
    let dir = TempDir::new().unwrap();
    let yaml_doc = concat!(
        "msg1: hello\n",
        "  \"world\n",
        "# claimlock: p46_yaml_after_dq_cont.txt (exists)\n",
        "msg2: hello\n",
        "  'world\n",
        "# claimlock: p46_yaml_after_sq_cont.txt (exists)\n",
        "msg3: hello\n",
        "\n",
        "  \"after_blank # claimlock: p46_yaml_inline_on_cont.txt (exists)\n",
        "outer:\n",
        "  inner: hello\n",
        "    \"nested_cont\n",
        "    'still_cont\n",
        "  quoted_next: \"# claimlock: fake_yaml_dedent_dq.txt (exists)\"\n",
        "  # claimlock: p46_yaml_after_nested.txt (exists)\n",
        "seq:\n",
        "  - item1\n",
        "    \"seq_cont\n",
        "  - \"# claimlock: fake_yaml_seq_dq.txt (exists)\"\n",
        "  - a: val1\n",
        "      \"seq_map_cont\n",
        "    b: '# claimlock: fake_yaml_seq_map_sq.txt (exists)'\n",
        "next_line_plain:\n",
        "  first\n",
        "  \"second\n",
        "# claimlock: p46_yaml_after_next_line_plain.txt (exists)\n",
        "next_line_quoted:\n",
        "  \"# claimlock: fake_yaml_next_line_quoted.txt (exists)\"\n",
        "flow_plain: [hello\n",
        "  \"world]\n",
        "# claimlock: p46_yaml_after_flow_plain.txt (exists)\n",
        "flow_quoted: [hello,\n",
        "  \"# claimlock: fake_yaml_flow_quoted.txt (exists)\"]\n",
        "# claimlock: p46_yaml_end.txt (exists)\n",
    );
    // Empirically confirm the YAML document parses cleanly with serde_yaml_ng.
    let parsed: serde_yaml_ng::Value = serde_yaml_ng::from_str(yaml_doc).unwrap();
    assert_eq!(parsed["msg1"].as_str(), Some("hello \"world"));
    assert_eq!(parsed["msg2"].as_str(), Some("hello 'world"));
    assert_eq!(parsed["msg3"].as_str(), Some("hello\n\"after_blank"));
    assert_eq!(
        parsed["outer"]["inner"].as_str(),
        Some("hello \"nested_cont 'still_cont")
    );
    assert_eq!(parsed["seq"][0].as_str(), Some("item1 \"seq_cont"));
    assert_eq!(parsed["seq"][2]["a"].as_str(), Some("val1 \"seq_map_cont"));
    assert_eq!(parsed["next_line_plain"].as_str(), Some("first \"second"));
    assert_eq!(parsed["flow_plain"][0].as_str(), Some("hello \"world"));

    fs::write(dir.path().join("plain.yaml"), yaml_doc).unwrap();

    // Act
    let res = scan_repo_with_limit(dir.path(), &["plain.yaml".to_owned()], 1024 * 1024).unwrap();

    // Assert
    assert_eq!(res.errors, Vec::new());
    assert_eq!(
        targets(&res),
        vec![
            "p46_yaml_after_dq_cont.txt",
            "p46_yaml_after_sq_cont.txt",
            "p46_yaml_inline_on_cont.txt",
            "p46_yaml_after_nested.txt",
            "p46_yaml_after_next_line_plain.txt",
            "p46_yaml_after_flow_plain.txt",
            "p46_yaml_end.txt",
        ]
    );
}

#[test]
fn test_generic_strings_pass46_csharp_interpolated_verbatim_strings() {
    // Arrange (#14): C# interpolated verbatim strings ($@"..." and @$"...") track `{...}`
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("Interp.cs"),
        concat!(
            "var s1 = $@\"prefix {\"a\"}\n",
            "// claimlock: fake_cs_interp_body.txt (exists)\n",
            "\"; // claimlock: p46_cs_after_s1.txt (exists)\n",
            "var s2 = $@\"prefix {\"\\\"\"}\"; // claimlock: p46_cs_after_esc_dq.txt (exists)\n",
            "var s3 = @$\"prefix {\"\\\"\"}\"; // claimlock: p46_cs_after_at_dollar_esc_dq.txt (exists)\n",
            "var s4 = $@\"escaped {{ // claimlock: fake_cs_escaped_brace.txt (exists)\n",
            "}} triple {{{ \"a\" }}}\n",
            "// claimlock: fake_cs_after_triple_brace.txt (exists)\n",
            "\"; // claimlock: p46_cs_after_braces.txt (exists)\n",
            "var s5 = $@\"nested {new { a = \"\\\"\", b = '}' }} + {$@\"inner {\"\\\"\"}\"}\n",
            "// claimlock: fake_cs_nested_interp.txt (exists)\n",
            "\"; // claimlock: p46_cs_after_nested.txt (exists)\n",
            "var s6 = @\"plain verbatim { // claimlock: fake_cs_plain_verbatim.txt (exists)\n",
            "}\"; // claimlock: p46_cs_after_plain_verbatim.txt (exists)\n",
        ),
    )
    .unwrap();
    let deep_cs = format!(
        "var d = {}x{}\n// claimlock: p46_cs_after_deep.txt (exists)\n",
        "$@\"{".repeat(120),
        "}\"".repeat(120)
    );
    fs::write(dir.path().join("Deep.cs"), &deep_cs).unwrap();

    // Act & Assert
    let res = scan_repo_with_limit(dir.path(), &["Interp.cs".to_owned()], 1024 * 1024).unwrap();
    assert_eq!(res.errors, Vec::new());
    assert_eq!(
        targets(&res),
        vec![
            "p46_cs_after_s1.txt",
            "p46_cs_after_esc_dq.txt",
            "p46_cs_after_at_dollar_esc_dq.txt",
            "p46_cs_after_braces.txt",
            "p46_cs_after_nested.txt",
            "p46_cs_after_plain_verbatim.txt",
        ]
    );
    let deep_res = scan_repo_with_limit(dir.path(), &["Deep.cs".to_owned()], 1024 * 1024).unwrap();
    assert_eq!(deep_res.errors, Vec::new());
    assert_eq!(targets(&deep_res), vec!["p46_cs_after_deep.txt"]);
}

#[test]
fn test_generic_strings_pass46_sql_double_quoted_ident_and_c_line_comment_splice() {
    // Arrange (#21, #22)
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("ident.sql"),
        concat!(
            "SELECT \"foo\\\" -- claimlock: p46_sql_dq_bs.txt (exists)\n",
            "SELECT \"foo\"\"-- claimlock: fake_sql_dq_doubled.txt (exists)\"\"bar\" -- claimlock: p46_sql_dq_doubled.txt (exists)\n",
            "SELECT \"multi\n",
            "-- claimlock: fake_sql_dq_multi.txt (exists)\n",
            "ident\" -- claimlock: p46_sql_dq_multi.txt (exists)\n",
            "SELECT 'sq ''-- claimlock: fake_sql_sq.txt (exists)''' -- claimlock: p46_sql_after_sq.txt (exists)\n",
        ),
    )
    .unwrap();
    fs::write(
        dir.path().join("comment_splice.c"),
        concat!(
            "// disabled: \\\n",
            "/*\n",
            "// claimlock: p46_c_after_spliced_block.txt (exists)\n",
            "// disabled: \\\n",
            "int x = 1; // claimlock: fake_c_spliced_code.txt (exists)\n",
            "// chained \\\n",
            "const char *s = \"unclosed \\\n",
            "/*\n",
            "// claimlock: p46_c_after_chained_splice.txt (exists)\n",
            "// even bs \\\\\n",
            "/*\n",
            "// claimlock: p46_c_after_even_bs_spliced_block.txt (exists)\n",
            "int sep = 0;\n",
            "// claimlock: p46_c_after_even_bs.txt (exists)\n",
            "// \\\n",
            "claimlock: p46_c_spliced_dir.txt (exists)\n",
        ),
    )
    .unwrap();
    fs::write(
        dir.path().join("comment_splice_crlf.cpp"),
        "// disabled: \\\r\n/*\r\n// claimlock: p46_cpp_crlf_splice.txt (exists)\r\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("no_splice.kt"),
        concat!(
            "// not spliced in Kotlin \\\n",
            "/*\n",
            "// claimlock: fake_kt_inside_block.txt (exists)\n",
            "*/\n",
            "// claimlock: p46_kt_after_block.txt (exists)\n",
        ),
    )
    .unwrap();

    // Act & Assert
    let cases: &[(&str, &[&str])] = &[
        (
            "ident.sql",
            &[
                "p46_sql_dq_bs.txt",
                "p46_sql_dq_doubled.txt",
                "p46_sql_dq_multi.txt",
                "p46_sql_after_sq.txt",
            ],
        ),
        (
            "comment_splice.c",
            &[
                "p46_c_after_spliced_block.txt",
                "p46_c_after_chained_splice.txt",
                "p46_c_after_even_bs_spliced_block.txt",
                "p46_c_after_even_bs.txt",
                "p46_c_spliced_dir.txt",
            ],
        ),
        ("comment_splice_crlf.cpp", &["p46_cpp_crlf_splice.txt"]),
        ("no_splice.kt", &["p46_kt_after_block.txt"]),
    ];
    for &(name, expected) in cases {
        let res = scan_repo_with_limit(dir.path(), &[name.to_owned()], 1024 * 1024).unwrap();
        assert_eq!(res.errors, Vec::new(), "{name}");
        assert_eq!(targets(&res), expected, "{name}");
    }
    let c_res =
        scan_repo_with_limit(dir.path(), &["comment_splice.c".to_owned()], 1024 * 1024).unwrap();
    let spliced_dir = c_res
        .directives
        .iter()
        .find(|d| d.target() == "p46_c_spliced_dir.txt")
        .unwrap();
    assert!(!spliced_dir.claim_text.contains("int x = 1"));
}

#[test]
fn test_generic_strings_pass47_csharp_raw_strings_and_interpolation_holes() {
    // Finding #8: C# 11 raw strings with 4+ quotes, inline quotes, and `$"""` / `$$"""` holes
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("Raw11.cs"),
        concat!(
            "var s1 = \"\"\"\"\n",
            "    \"\"\"\n",
            "    // claimlock: fake_cs_raw_4q.txt (exists)\n",
            "    \"\"\"\";\n",
            "// claimlock: p47_cs_after_4q.txt (exists)\n",
            "var s2 = \"\"\"\"a\"\"\" // claimlock: fake_cs_inline_4q.txt (exists) \"\"\"\";\n",
            "// claimlock: p47_cs_after_inline_4q.txt (exists)\n",
            "var s3 = $\"\"\"\n",
            "    { \"x\" /* claimlock: p47_cs_interp_hole.txt (exists) */ }\n",
            "    // claimlock: fake_cs_after_interp_hole.txt (exists)\n",
            "    \"\"\";\n",
            "var s4 = $$\"\"\"\n",
            "    { // claimlock: fake_cs_single_brace_in_2dollar.txt (exists) }\n",
            "    {{ new { a = \"}\" } /* claimlock: p47_cs_2dollar_hole.txt (exists) */ }}\n",
            "    {{{ \"y\" /* claimlock: p47_cs_2dollar_triple_brace.txt (exists) */ }}}\n",
            "    // claimlock: fake_cs_after_2dollar.txt (exists)\n",
            "    \"\"\";\n",
            "// claimlock: p47_cs_end.txt (exists)\n",
        ),
    )
    .unwrap();

    let res = scan_repo_with_limit(dir.path(), &["Raw11.cs".to_owned()], 1024 * 1024).unwrap();
    assert_eq!(res.errors, Vec::new());
    assert_eq!(
        targets(&res),
        vec![
            "p47_cs_after_4q.txt",
            "p47_cs_after_inline_4q.txt",
            "p47_cs_interp_hole.txt",
            "p47_cs_2dollar_hole.txt",
            "p47_cs_2dollar_triple_brace.txt",
            "p47_cs_end.txt",
        ]
    );
}

#[test]
fn test_generic_strings_pass47_sql_dollar_quotes_and_escape_strings() {
    // Finding #9: PostgreSQL `$$...$$`, `$tag$...$tag$`, and `E'...'` / `e'...'`
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("pg.sql"),
        concat!(
            "CREATE FUNCTION f() AS $$\n",
            "-- claimlock: fake_sql_dollar_empty.txt (exists)\n",
            "$$;\n",
            "-- claimlock: p47_sql_after_empty_dollar.txt (exists)\n",
            "CREATE FUNCTION g() AS $body_1$\n",
            "$$ still inside $other$\n",
            "-- claimlock: fake_sql_dollar_tag.txt (exists)\n",
            "$body_1$;\n",
            "-- claimlock: p47_sql_after_tag_dollar.txt (exists)\n",
            "SELECT E'it\\'s -- claimlock: fake_sql_esc_upper.txt (exists)';\n",
            "-- claimlock: p47_sql_after_esc_upper.txt (exists)\n",
            "SELECT e'it''s \\' -- claimlock: fake_sql_esc_lower.txt (exists)';\n",
            "-- claimlock: p47_sql_after_esc_lower.txt (exists)\n",
            "SELECT E'C:\\\\'; -- claimlock: p47_sql_after_esc_bs.txt (exists)\n",
            "SELECT E'multi\n",
            "-- claimlock: fake_sql_esc_multi.txt (exists)\n",
            "\\'still'; -- claimlock: p47_sql_after_esc_multi.txt (exists)\n",
            "SELECT TABLE'\\'; -- claimlock: p47_sql_table_not_esc.txt (exists)\n",
            "SELECT $1 + $2; -- claimlock: p47_sql_pos_params.txt (exists)\n",
            "SELECT a$b$c; -- claimlock: p47_sql_ident_dollars.txt (exists)\n",
        ),
    )
    .unwrap();

    let res = scan_repo_with_limit(dir.path(), &["pg.sql".to_owned()], 1024 * 1024).unwrap();
    assert_eq!(res.errors, Vec::new());
    assert_eq!(
        targets(&res),
        vec![
            "p47_sql_after_empty_dollar.txt",
            "p47_sql_after_tag_dollar.txt",
            "p47_sql_after_esc_upper.txt",
            "p47_sql_after_esc_lower.txt",
            "p47_sql_after_esc_bs.txt",
            "p47_sql_after_esc_multi.txt",
            "p47_sql_table_not_esc.txt",
            "p47_sql_pos_params.txt",
            "p47_sql_ident_dollars.txt",
        ]
    );
}

#[test]
fn test_generic_strings_pass47_c_cpp_spliced_comments_and_digit_separators() {
    // Findings #20 & #21: spliced `//` mid-comment vs empty prefix, spliced `//` & `/*` openers,
    // and spliced C++14 digit separators
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("splice20.c"),
        concat!(
            "// first line \\\n",
            "claimlock: fake_mid_comment.txt (exists)\n",
            "int x = 1;\n",
            "// \\\n",
            "claimlock: p47_c_empty_prefix_splice.txt (exists)\n",
            "int y = 2;\n",
            "// \\\n",
            "// claimlock: fake_double_slash_after_splice.txt (exists)\n",
            "/\\\n",
            "/ claimlock: p47_c_spliced_slash_opener.txt (exists)\n",
            "int z = 3;\n",
            "/\\\n",
            "\\\n",
            "/ claimlock: p47_c_chained_spliced_opener.txt (exists)\n",
            "/\\\n",
            "* claimlock: p47_c_spliced_block_opener.txt (exists) */\n",
            "/* closed */\\\n",
            "/ not_a_comment\n",
            "// claimlock: p47_c_after_closed_block_splice.txt (exists)\n",
            "#define U https:/\\\n",
            "/claimlock: fake_pp_spliced_url.txt (exists)\n",
        ),
    )
    .unwrap();
    fs::write(
        dir.path().join("splice21.cpp"),
        concat!(
            "int x = 1\\\n",
            "'000; // claimlock: p47_cpp_spliced_dec_sep.txt (exists)\n",
            "int h = 0x1a\\\n",
            "'bc; // claimlock: p47_cpp_spliced_hex_sep.txt (exists)\n",
            "int m = 1\\\n",
            "\\\n",
            "'000; // claimlock: p47_cpp_chained_spliced_sep.txt (exists)\n",
            "int a = 1'\\\n",
            "000; // claimlock: p47_cpp_spliced_after_sep.txt (exists)\n",
            "char c = u8\\\n",
            "'a'; // claimlock: p47_cpp_spliced_u8_char.txt (exists)\n",
        ),
    )
    .unwrap();

    let c_res = scan_repo_with_limit(dir.path(), &["splice20.c".to_owned()], 1024 * 1024).unwrap();
    let cpp_res =
        scan_repo_with_limit(dir.path(), &["splice21.cpp".to_owned()], 1024 * 1024).unwrap();

    assert_eq!(c_res.errors, Vec::new());
    assert_eq!(
        targets(&c_res),
        vec![
            "p47_c_empty_prefix_splice.txt",
            "p47_c_spliced_slash_opener.txt",
            "p47_c_chained_spliced_opener.txt",
            "p47_c_spliced_block_opener.txt",
            "p47_c_after_closed_block_splice.txt",
        ]
    );
    assert_eq!(c_res.directives[0].claim_text, "int y = 2;");
    assert_eq!(c_res.directives[1].claim_text, "int z = 3;");

    assert_eq!(cpp_res.errors, Vec::new());
    assert_eq!(
        targets(&cpp_res),
        vec![
            "p47_cpp_spliced_dec_sep.txt",
            "p47_cpp_spliced_hex_sep.txt",
            "p47_cpp_chained_spliced_sep.txt",
            "p47_cpp_spliced_after_sep.txt",
            "p47_cpp_spliced_u8_char.txt",
        ]
    );
}

#[test]
fn test_generic_strings_pass48_dotenv_perf_linear() {
    // Finding #1: 200 KiB `.env` with `("A"*(N/2)) + "==" + ('="'*(N/4))` scans in O(N) (<20ms).
    let n = 200 * 1024usize;
    let payload = format!(
        "{}=={}\n# claimlock: p48_dotenv_perf.txt (exists)\n",
        "A".repeat(n / 2),
        "=\"".repeat(n / 4),
    );
    let mut lex = super::GenericScanState::new();
    let syn = crate::scanner::syntax_table::generic_comment_syntax_for_path(".env");
    let lines: Vec<&str> = payload.split('\n').collect();

    let t0 = Instant::now();
    let mut found_segs = 0usize;
    for &line in &lines {
        let (_, segs) = lex.extract_line_segments(line, syn);
        found_segs += segs.len();
    }
    let elapsed = t0.elapsed();

    assert_eq!(found_segs, 1);
    assert!(
        elapsed.as_millis() < 20,
        "expected O(N) dotenv scan (<20ms) on 200 KiB payload, took {elapsed:?}"
    );

    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join(".env"), &payload).unwrap();
    let res = scan_repo_with_limit(dir.path(), &[".env".to_owned()], 1024 * 1024).unwrap();
    assert_eq!(res.errors, Vec::new());
    assert_eq!(targets(&res), vec!["p48_dotenv_perf.txt"]);
}

#[test]
fn test_generic_strings_pass48_c_even_splice_and_block_close() {
    // Findings #4 & #5
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("p48.c"),
        concat!(
            // #4 Repro 1: even trailing backslashes splice strings (no FP on line 2)
            "const char *s1 = \"hello \\\\\n",
            "n // claimlock: fake_p48_c4_r1.txt (exists) \\\n",
            "\";\n",
            // #4 Repro 2: even trailing backslashes escape first byte `n`, then `"` closes string
            "const char *s2 = \"hello \\\\\n",
            "n\"; // claimlock: p48_c4_r2.txt (exists)\n",
            // #4 Repro 3: even trailing backslashes splice `//` comment across `/*`
            "// note \\\\\n",
            "/*\n",
            "// claimlock: p48_c4_r3.txt (exists)\n",
            // #4 Edge cases: k=2 escaped quote stays open; k=3 closes; k=2+k=1 chain stays escaped;
            // k=2+k=2 chain closes; char literal `\\` + `\nn'`; `/\\` is NOT spliced `//`
            "const char *s3 = \"hello \\\\\n",
            "\" // claimlock: fake_p48_c4_k2q.txt (exists) \\\n",
            "\"; // claimlock: p48_c4_k2q_after.txt (exists)\n",
            "const char *s4 = \"hello \\\\\\\n",
            "\"; // claimlock: p48_c4_k3.txt (exists)\n",
            "const char *s5 = \"hello \\\\\n",
            "\\\n",
            "\" // claimlock: fake_p48_c4_k2_k1.txt (exists) \\\n",
            "\"; // claimlock: p48_c4_k2_k1_after.txt (exists)\n",
            "const char *s6 = \"hello \\\\\n",
            "\\\\\n",
            "\"; // claimlock: p48_c4_k2_k2.txt (exists)\n",
            "int ch = '\\\\\n",
            "n'; // claimlock: p48_c4_char.txt (exists)\n",
            "int bad_slash = 1 /\\\\\n",
            "/ claimlock: fake_p48_c4_double_bs_slash.txt (exists)\n",
            // #5 Repro & edge cases: spliced block comment closer `*\\\n/`
            "/* block comment *\\\n",
            "/\n",
            "// claimlock: p48_c5_repro.txt (exists)\n",
            "/* chained *\\\n",
            "\\\n",
            "/ // claimlock: p48_c5_chained.txt (exists)\n",
            "/**\\\n",
            "/\n",
            "// claimlock: p48_c5_empty_block.txt (exists)\n",
            "/*\\\n",
            "/\n",
            "// claimlock: fake_p48_c5_slash_star_slash.txt (exists)\n",
            "*/\n",
            "// claimlock: p48_c5_after_non_close.txt (exists)\n",
            "/* even *\\\\\n",
            "/\n",
            "// claimlock: fake_p48_c5_even_bs.txt (exists)\n",
            "*/\n",
            "// claimlock: p48_c5_after_even_bs.txt (exists)\n",
            "/\\\n",
            "**\\\n",
            "/\n",
            "// claimlock: p48_c5_both_spliced.txt (exists)\n",
        ),
    )
    .unwrap();

    let c_res = scan_repo_with_limit(dir.path(), &["p48.c".to_owned()], 1024 * 1024).unwrap();
    assert_eq!(c_res.errors, Vec::new());
    assert_eq!(
        targets(&c_res),
        vec![
            "p48_c4_r2.txt",
            "p48_c4_r3.txt",
            "p48_c4_k2q_after.txt",
            "p48_c4_k3.txt",
            "p48_c4_k2_k1_after.txt",
            "p48_c4_k2_k2.txt",
            "p48_c4_char.txt",
            "p48_c5_repro.txt",
            "p48_c5_chained.txt",
            "p48_c5_empty_block.txt",
            "p48_c5_after_non_close.txt",
            "p48_c5_after_even_bs.txt",
            "p48_c5_both_spliced.txt",
        ]
    );
}

#[test]
fn test_generic_strings_pass48_cpp_spliced_raw_prefix() {
    // Finding #12: C++ spliced raw string prefixes (`R\\\n"`, `u8R\\\n"`, `u8\\\nR\\\n"`, `u\\\n8R"`)
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("p48.cpp"),
        concat!(
            "const char *r1 = R\\\n",
            "\"(\n",
            "// claimlock: fake_p48_cpp12_r1.txt (exists)\n",
            ")\"; // claimlock: p48_cpp12_r1_after.txt (exists)\n",
            "const char8_t *r2 = u8R\\\n",
            "\"d(\n",
            "// claimlock: fake_p48_cpp12_r2.txt (exists)\n",
            ")d\"; // claimlock: p48_cpp12_r2_after.txt (exists)\n",
            "const char8_t *r3 = u8\\\n",
            "R\\\n",
            "\"(\n",
            "// claimlock: fake_p48_cpp12_r3.txt (exists)\n",
            ")\"; // claimlock: p48_cpp12_r3_after.txt (exists)\n",
            "const char8_t *r4 = u\\\n",
            "8R\"(\n",
            "// claimlock: fake_p48_cpp12_r4.txt (exists)\n",
            ")\"; // claimlock: p48_cpp12_r4_after.txt (exists)\n",
            "const char *r5 = R\\\n",
            "\\\n",
            "\"(\n",
            "// claimlock: fake_p48_cpp12_r5.txt (exists)\n",
            ")\"; // claimlock: p48_cpp12_r5_after.txt (exists)\n",
            // Negative controls: ident-glued `foo\\\nR"(` and even-bs `R\\\\\n"(` do NOT open raw string
            "int foo\\\n",
            "R\"(\"; // claimlock: p48_cpp12_ident_blocked.txt (exists)\n",
            "int x = R\\\\\n",
            "\"(\"; // claimlock: p48_cpp12_even_bs_not_raw.txt (exists)\n",
        ),
    )
    .unwrap();

    let cpp_res = scan_repo_with_limit(dir.path(), &["p48.cpp".to_owned()], 1024 * 1024).unwrap();
    assert_eq!(cpp_res.errors, Vec::new());
    assert_eq!(
        targets(&cpp_res),
        vec![
            "p48_cpp12_r1_after.txt",
            "p48_cpp12_r2_after.txt",
            "p48_cpp12_r3_after.txt",
            "p48_cpp12_r4_after.txt",
            "p48_cpp12_r5_after.txt",
            "p48_cpp12_ident_blocked.txt",
            "p48_cpp12_even_bs_not_raw.txt",
        ]
    );
}

#[test]
fn test_generic_strings_pass48_csharp_regular_interp_and_format_specifiers() {
    // Findings #6 & #7
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("P48.cs"),
        concat!(
            // #6 Repros: regular `$"..."` with quotes, escaped quotes, and C# 11 multiline holes
            "var s1 = $\"prefix {x ?? \" // claimlock: fake_p48_cs6_r1.txt (exists) \"}\";\n",
            "var s2 = $\"prefix {x ?? \"a\\\"b\"}\"; // claimlock: p48_cs6_r2.txt (exists)\n",
            "var s3 = $\"prefix {\n",
            "    x // claimlock: p48_cs6_in_hole.txt (exists)\n",
            "} // claimlock: fake_p48_cs6_r3.txt (exists)\";\n",
            "// claimlock: p48_cs6_after_r3.txt (exists)\n",
            // #7 Repros: format specifiers across $@"...", $"...", $"""...""", $$"""..."""
            "var f1 = $@\"{x: // claimlock: fake_p48_cs7_r1.txt (exists)}\";\n",
            "// claimlock: p48_cs7_r1_after.txt (exists)\n",
            "var f2 = $@\"{x:/*}\";\n",
            "// claimlock: p48_cs7_r2_after.txt (exists)\n",
            "var f3 = $\"\"\"{x:/*}\"\"\";\n",
            "// claimlock: p48_cs7_r3_after.txt (exists)\n",
            "var f4 = $\"{(cond ? a : b):/*} // claimlock: fake_p48_cs7_reg.txt (exists)\";\n",
            "// claimlock: p48_cs7_reg_after.txt (exists)\n",
            "var f5 = $\"{global::System.Math.PI:/*}\";\n",
            "// claimlock: p48_cs7_alias_after.txt (exists)\n",
            "var f6 = $$\"\"\"{{x:/* } */}}\"\"\";\n",
            "// claimlock: p48_cs7_2dollar_after.txt (exists)\n",
            "var f7 = $@\"{x:\n",
            "// claimlock: fake_p48_cs7_verbatim_multi_fmt.txt (exists)\n",
            "}\";\n",
            "// claimlock: p48_cs7_verbatim_multi_after.txt (exists)\n",
            "var f8 = $\"{arr[1..2]:/*}\" + $\"{new { A = 1 }:/*}\";\n",
            "// claimlock: p48_cs7_delims_after.txt (exists)\n",
        ),
    )
    .unwrap();

    let res = scan_repo_with_limit(dir.path(), &["P48.cs".to_owned()], 1024 * 1024).unwrap();
    assert_eq!(res.errors, Vec::new());
    assert_eq!(
        targets(&res),
        vec![
            "p48_cs6_r2.txt",
            "p48_cs6_in_hole.txt",
            "p48_cs6_after_r3.txt",
            "p48_cs7_r1_after.txt",
            "p48_cs7_r2_after.txt",
            "p48_cs7_r3_after.txt",
            "p48_cs7_reg_after.txt",
            "p48_cs7_alias_after.txt",
            "p48_cs7_2dollar_after.txt",
            "p48_cs7_verbatim_multi_after.txt",
            "p48_cs7_delims_after.txt",
        ]
    );
}

#[test]
fn test_generic_strings_pass48_swift_raw_sql_dash_and_php_binary_strings() {
    // Findings #11, #17, #18
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("p48.swift"),
        concat!(
            "let q = #\"\"\"#\n",
            "// claimlock: p48_swift11_r1.txt (exists)\n",
            "let r = #\"\"\"hello\"\"# // claimlock: p48_swift11_r2.txt (exists)\n",
            "let e = #\"\"# // claimlock: p48_swift11_empty.txt (exists)\n",
            "let m = #\"\"\"   \n",
            "// claimlock: fake_p48_swift11_multi.txt (exists)\n",
            "\"\"\"# // claimlock: p48_swift11_multi_after.txt (exists)\n",
        ),
    )
    .unwrap();
    fs::write(
        dir.path().join("p48.sql"),
        concat!(
            "CREATE TABLE t (\n",
            "  id INT,-- claimlock: p48_sql17_comma.txt (exists)\n",
            "  name TEXT\n",
            ");\n",
            "SELECT (1)-- claimlock: p48_sql17_paren.txt (exists)\n",
        ),
    )
    .unwrap();
    fs::write(
        dir.path().join("p48.php"),
        concat!(
            "<?php\n",
            "$s = b'hello // claimlock: fake_p48_php18_lower.txt (exists)';\n",
            "$t = B'world // claimlock: fake_p48_php18_upper.txt (exists)';\n",
            "$u = $a.b'concat /* claimlock: fake_p48_php18_dot.txt (exists) */';\n",
            "// claimlock: p48_php18_real.txt (exists)\n",
        ),
    )
    .unwrap();

    let sw = scan_repo_with_limit(dir.path(), &["p48.swift".to_owned()], 1024 * 1024).unwrap();
    let sql = scan_repo_with_limit(dir.path(), &["p48.sql".to_owned()], 1024 * 1024).unwrap();
    let php = scan_repo_with_limit(dir.path(), &["p48.php".to_owned()], 1024 * 1024).unwrap();

    assert_eq!(sw.errors, Vec::new());
    assert_eq!(
        targets(&sw),
        vec![
            "p48_swift11_r1.txt",
            "p48_swift11_r2.txt",
            "p48_swift11_empty.txt",
            "p48_swift11_multi_after.txt",
        ]
    );
    assert_eq!(sql.errors, Vec::new());
    assert_eq!(
        targets(&sql),
        vec!["p48_sql17_comma.txt", "p48_sql17_paren.txt"]
    );
    assert_eq!(php.errors, Vec::new());
    assert_eq!(targets(&php), vec!["p48_php18_real.txt"]);
}

#[test]
fn test_generic_strings_pass49_php_multiline_strings_heredoc_and_nowdoc() {
    // Finding #10: PHP multiline `'...'`, `"..."`, `b'...'`, `B"..."`, heredocs `<<<EOF` /
    // `<<<"EOF"`, nowdocs `<<<'NOW'`, and PHP 7.3+ flexible indented closing markers.
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("p49.php"),
        concat!(
            "<?php\n",
            "$dq = \"line1\n",
            "// claimlock: fake_p49_php_dq_slash.txt (exists)\n",
            "# claimlock: fake_p49_php_dq_hash.txt (exists)\n",
            "escaped \\\" // claimlock: fake_p49_php_dq_esc.txt (exists)\n",
            "line2\"; // claimlock: p49_php_after_dq.txt (exists)\n",
            "$sq = 'line1\n",
            "// claimlock: fake_p49_php_sq_slash.txt (exists)\n",
            "it\\'s still inside /* claimlock: fake_p49_php_sq_block.txt (exists) */\n",
            "trailing\\\\'; // claimlock: p49_php_after_sq.txt (exists)\n",
            "$bsq = b'multi\n",
            "// claimlock: fake_p49_php_bsq.txt (exists)\n",
            "end'; // claimlock: p49_php_after_bsq.txt (exists)\n",
            "$eol_bs = 'ends with bs\\\n",
            "'; // claimlock: p49_php_after_eol_bs.txt (exists)\n",
            "$hd1 = <<<EOF\n",
            "EOF_MORE\n",
            "EOF2\n",
            "\n",
            "// claimlock: fake_p49_php_hd1.txt (exists)\n",
            "EOF;\n",
            "$hd2 = <<<  \"DOC\"\n",
            "# claimlock: fake_p49_php_hd2.txt (exists)\n",
            "    DOC; // claimlock: p49_php_inline_after_hd2.txt (exists)\n",
            "$nd1 = <<<'NOW'\n",
            "/* claimlock: fake_p49_php_nd1.txt (exists) */\n",
            "\tNOW, // claimlock: p49_php_inline_after_nd1.txt (exists)\n",
            "$arr = [b<<<\t'IND'\n",
            "// claimlock: fake_p49_php_ind.txt (exists)\n",
            "    IND];\n",
            "// claimlock: p49_php_real_slash.txt (exists)\n",
            "# claimlock: p49_php_real_hash.txt (exists)\n",
        ),
    )
    .unwrap();

    let res = scan_repo_with_limit(dir.path(), &["p49.php".to_owned()], 1024 * 1024).unwrap();
    assert_eq!(res.errors, Vec::new());
    assert_eq!(
        targets(&res),
        vec![
            "p49_php_after_dq.txt",
            "p49_php_after_sq.txt",
            "p49_php_after_bsq.txt",
            "p49_php_after_eol_bs.txt",
            "p49_php_inline_after_hd2.txt",
            "p49_php_inline_after_nd1.txt",
            "p49_php_real_slash.txt",
            "p49_php_real_hash.txt",
        ]
    );
}
