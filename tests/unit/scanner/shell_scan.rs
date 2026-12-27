use std::fs;
use std::time::Instant;

use tempfile::TempDir;

use super::*;
use crate::scanner::{ScanResult, scan_repo_with_limit};

fn targets(res: &ScanResult) -> Vec<String> {
    res.directives
        .iter()
        .map(crate::models::Directive::target)
        .collect()
}

#[test]
fn test_shell_scan_pass45_heredoc_midword_hash_and_double_quoted_backslash() {
    // Arrange (#11.1 & #11.2): mid-word `#` is part of delimiter; word-start `#` stops;
    // double-quoted heredoc unescapes only `$`, `` ` ``, `"`, `\`.
    let (h1, end1) = parse_shell_heredoc_operator("cat <<EOF#1 # note", 4).unwrap();
    assert_eq!(h1.delimiter, b"EOF#1");
    assert_eq!(end1, 11);

    let (h2, _) = parse_shell_heredoc_operator("cat <<\"\"#1", 4).unwrap();
    assert_eq!(h2.delimiter, b"#1");

    assert!(parse_shell_heredoc_operator("cat <<# comment", 4).is_none());

    let (h3, _) = parse_shell_heredoc_operator("cat <<\"E\\OF\"", 4).unwrap();
    assert_eq!(h3.delimiter, b"E\\OF");

    let (h4, _) = parse_shell_heredoc_operator("cat <<\"E\\$F\\`G\\\"H\\\\I\"", 4).unwrap();
    assert_eq!(h4.delimiter, b"E$F`G\"H\\I");
}

#[test]
fn test_shell_scan_pass45_all_four_bugs_and_semicolon_hash_end_to_end() {
    // Arrange (#11.1, #11.2, #11.3, #11.4 & #9 shell `;#`)
    let dir = TempDir::new().unwrap();
    let script = concat!(
        // #11.1: mid-word `#` in heredoc delimiter
        "cat <<EOF#1 # claimlock: real_heredoc_hash_hdr.txt (exists)\n",
        "EOF\n",
        "# claimlock: fake_inside_eof_hash1.txt (exists)\n",
        "EOF#1\n",
        "# claimlock: real_after_eof_hash1.txt (exists)\n",
        // #11.2: double-quoted heredoc backslash preserves `\O`
        "cat <<\"E\\OF\"\n",
        "EOF\n",
        "# claimlock: fake_inside_dq_bs_heredoc.txt (exists)\n",
        "E\\OF\n",
        "# claimlock: real_after_dq_bs_heredoc.txt (exists)\n",
        // #11.3: nested $(...) / ${...} inside "..." and unquoted ${...}
        "ver=\"$(printf '1.0' | tr -d '\"')\" # claimlock: real_after_cmdsubst_dq.txt (exists)\n",
        "x=\"$(echo \" # claimlock: fake_in_cmdsubst_dq.txt (exists)\")\" # claimlock: real_after_nested_dq.txt (exists)\n",
        "y=${a:- # claimlock: fake_in_unquoted_param.txt (exists) } # claimlock: real_after_unquoted_param.txt (exists)\n",
        "z=\"${a:-\" # claimlock: fake_in_dq_param.txt (exists) \"}\" # claimlock: real_after_dq_param.txt (exists)\n",
        "w=\"${a:-don't}\" # claimlock: real_after_dq_param_apostrophe.txt (exists)\n",
        "u=${a:-'}'} # claimlock: real_after_sq_param_brace.txt (exists)\n",
        "m=\"$(\n",
        "  echo \"# claimlock: fake_multi_cmdsubst.txt (exists)\"\n",
        ")\" # claimlock: real_after_multi_cmdsubst.txt (exists)\n",
        // #11.4: nested subshell `((echo hi) && cat <<EOF)` queues heredoc
        "((echo hi) && cat <<EOF)\n",
        "# claimlock: fake_nested_subshell_heredoc.txt (exists)\n",
        "EOF\n",
        "# claimlock: real_after_nested_subshell.txt (exists)\n",
        // #9: `;#` still starts comments in Shell dialects
        "echo ok;# claimlock: real_shell_semi_hash.txt (exists)\n",
    );

    for name in ["run.sh", "run.bash", "run.zsh", "run.ksh"] {
        fs::write(dir.path().join(name), script).unwrap();
        let res = scan_repo_with_limit(dir.path(), &[name.to_owned()], 1024 * 1024).unwrap();
        assert_eq!(res.errors, Vec::new(), "{name}");
        assert_eq!(
            targets(&res),
            vec![
                "real_heredoc_hash_hdr.txt",
                "real_after_eof_hash1.txt",
                "real_after_dq_bs_heredoc.txt",
                "real_after_cmdsubst_dq.txt",
                "real_after_nested_dq.txt",
                "real_after_unquoted_param.txt",
                "real_after_dq_param.txt",
                "real_after_dq_param_apostrophe.txt",
                "real_after_sq_param_brace.txt",
                "real_after_multi_cmdsubst.txt",
                "real_after_nested_subshell.txt",
                "real_shell_semi_hash.txt",
            ],
            "{name}"
        );
    }
}

#[test]
fn test_shell_scan_nesting_stack_is_bounded_and_linear() {
    let deep = format!(
        "x={}{}{}\n# claimlock: after_deep.txt (exists)\n",
        "\"$(".repeat(200),
        "echo hi",
        ")\"".repeat(200)
    );
    let mut state = ShellScanState::new();
    for line in deep.lines() {
        let _ = state.extract_line_segments(line);
    }
    assert!(state.stack.len() <= MAX_SHELL_NESTING);
}

fn assert_shell_targets(script: &str, expected: &[&str]) {
    let dir = TempDir::new().unwrap();
    for name in ["p46.sh", "p46.bash", "p46.zsh", "p46.ksh"] {
        fs::write(dir.path().join(name), script).unwrap();
        let res = scan_repo_with_limit(dir.path(), &[name.to_owned()], 1024 * 1024).unwrap();
        assert_eq!(res.errors, Vec::new(), "{name}");
        assert_eq!(targets(&res), expected, "{name}");
    }
}

#[test]
fn test_shell_scan_pass46_backticks_and_scoped_heredocs() {
    // Arrange (#10, #11): backtick substitutions and heredoc scoping inside $(...) / `...`
    let script = concat!(
        "x=`echo ok # comment` ; # claimlock: p46_bt_after.txt (exists)\n",
        "x=`echo ok # claimlock: p46_bt_inner.txt (exists)` ; echo hi\n",
        "x=\"`echo \\\"# claimlock: fake_bt_dq_inner.txt (exists)\\\"` # claimlock: fake_bt_dq_outer.txt (exists)\" # claimlock: p46_bt_dq_after.txt (exists)\n",
        "x=\"`echo \\\"a\\\\\\\"b\\\" # claimlock: p46_bt_dq_esc.txt (exists)`\"\n",
        "x=`echo \\`echo ok # claimlock: p46_bt_nested_inner.txt (exists)\\` # claimlock: p46_bt_nested_outer.txt (exists)`\n",
        "x=`echo ok # comment \\` still comment` ; # claimlock: p46_bt_esc_in_comment.txt (exists)\n",
        "x=`cat <<BTEOF\n",
        "# claimlock: fake_in_bt_heredoc.txt (exists)\n",
        "BTEOF\n",
        "` # claimlock: p46_after_bt_heredoc.txt (exists)\n",
        "x=\"$(cat <<EOF)\n",
        "# claimlock: fake_in_dq_after_closed_cmdsubst.txt (exists)\n",
        "EOF\n",
        "\"\n",
        "# claimlock: p46_after_closed_cmdsubst_heredoc.txt (exists)\n",
        "x=\"`cat <<EOF`\n",
        "# claimlock: fake_in_dq_after_closed_bt.txt (exists)\n",
        "EOF\n",
        "\"\n",
        "# claimlock: p46_after_closed_bt_heredoc.txt (exists)\n",
        "x=\"$(cat <<EOF\n",
        "# claimlock: fake_in_live_cmdsubst_heredoc.txt (exists)\n",
        "EOF\n",
        ")\"\n",
        "# claimlock: p46_after_live_cmdsubst_heredoc.txt (exists)\n",
        "x=$(cat <<EOF)\n",
        "# claimlock: p46_after_unquoted_closed_cmdsubst.txt (exists)\n",
        "echo \"literal <<EOF\"\n",
        "# claimlock: p46_after_literal_heredoc_in_dq.txt (exists)\n",
        "cat <<DEFER; d=\"line1\n",
        "# claimlock: fake_in_deferred_dq.txt (exists)\n",
        "line2\"\n",
        "# claimlock: fake_in_deferred_heredoc.txt (exists)\n",
        "DEFER\n",
        "# claimlock: p46_after_deferred_heredoc.txt (exists)\n",
    );

    assert_shell_targets(
        script,
        &[
            "p46_bt_after.txt",
            "p46_bt_inner.txt",
            "p46_bt_dq_after.txt",
            "p46_bt_dq_esc.txt",
            "p46_bt_nested_inner.txt",
            "p46_bt_nested_outer.txt",
            "p46_bt_esc_in_comment.txt",
            "p46_after_bt_heredoc.txt",
            "p46_after_closed_cmdsubst_heredoc.txt",
            "p46_after_closed_bt_heredoc.txt",
            "p46_after_live_cmdsubst_heredoc.txt",
            "p46_after_unquoted_closed_cmdsubst.txt",
            "p46_after_literal_heredoc_in_dq.txt",
            "p46_after_deferred_heredoc.txt",
        ],
    );
}

#[test]
fn test_shell_scan_pass46_continuations_and_comment_boundaries() {
    // Arrange (#12, #19): `\` continuations and POSIX operator `#` boundaries
    let script = concat!(
        "echo foo\\\n",
        "# claimlock: fake_line_cont_word.txt (exists)\n",
        "echo foo \\\n",
        "# claimlock: p46_line_cont_after_ws.txt (exists)\n",
        "echo foo\\\\\n",
        "# claimlock: p46_even_bs_before_nl.txt (exists)\n",
        "# comment with trailing \\\n",
        "# claimlock: p46_after_comment_trailing_bs.txt (exists)\n",
        "echo 'sq trailing \\\n",
        "# claimlock: fake_in_sq_trailing_bs.txt (exists)'\n",
        "# claimlock: p46_after_sq_trailing_bs.txt (exists)\n",
        "cat <<EO\\\n",
        "F\n",
        "# claimlock: fake_in_split_delim.txt (exists)\n",
        "EOF\n",
        "# claimlock: p46_after_split_delim.txt (exists)\n",
        "cat <<EO\\\n",
        "F # claimlock: p46_split_delim_inline_comment.txt (exists)\n",
        "# claimlock: fake_in_split_delim2.txt (exists)\n",
        "EOF\n",
        "# claimlock: p46_after_split_delim2.txt (exists)\n",
        "cat <<EOF \\\n",
        "; echo hi\n",
        "# claimlock: fake_in_cont_heredoc.txt (exists)\n",
        "EOF\n",
        "# claimlock: p46_after_cont_heredoc.txt (exists)\n",
        "(echo a)# claimlock: p46_boundary_rparen.txt (exists)\n",
        "true &# claimlock: p46_boundary_amp.txt (exists)\n",
        "true &&# claimlock: p46_boundary_and.txt (exists)\n",
        "true\n",
        "false ||# claimlock: p46_boundary_or.txt (exists)\n",
        "true\n",
        "echo ok |# claimlock: p46_boundary_pipe.txt (exists)\n",
        "cat\n",
        "(# claimlock: p46_boundary_lparen.txt (exists)\n",
        "echo ok)\n",
        "echo $(# claimlock: p46_boundary_cmdsubst_lparen.txt (exists)\n",
        "echo ok)\n",
        "echo $# claimlock: fake_dollar_hash.txt (exists)\n",
        "echo a#claimlock: fake_midword_hash.txt (exists)\n",
    );

    assert_shell_targets(
        script,
        &[
            "p46_line_cont_after_ws.txt",
            "p46_even_bs_before_nl.txt",
            "p46_after_comment_trailing_bs.txt",
            "p46_after_sq_trailing_bs.txt",
            "p46_after_split_delim.txt",
            "p46_split_delim_inline_comment.txt",
            "p46_after_split_delim2.txt",
            "p46_after_cont_heredoc.txt",
            "p46_boundary_rparen.txt",
            "p46_boundary_amp.txt",
            "p46_boundary_and.txt",
            "p46_boundary_or.txt",
            "p46_boundary_pipe.txt",
            "p46_boundary_lparen.txt",
            "p46_boundary_cmdsubst_lparen.txt",
        ],
    );
}

#[test]
fn test_shell_scan_pass46_case_in_cmdsubst() {
    // Arrange (#20): `case ... in pat) ... esac` inside `$(...)` must not prematurely pop CmdSubst
    let script = concat!(
        "y=\"$(\n",
        "  case \"$x\" in\n",
        "    a) echo 'hello \" world' ;;\n",
        "  esac\n",
        ")\"\n",
        "# claimlock: p46_after_case_in_cmdsubst.txt (exists)\n",
        "y=\"$(\n",
        "  if true; then\n",
        "    case \"$x\" in\n",
        "      (a|b) (echo 'sub \"') ;;\n",
        "      c) case \"$z\" in d) echo esac ;; esac ;;\n",
        "      e) echo 'last \" arm'\n",
        "    esac\n",
        "  fi\n",
        ")\"\n",
        "# claimlock: p46_after_nested_case_in_cmdsubst.txt (exists)\n",
        "y=\"$(echo case)\" # claimlock: p46_after_case_arg.txt (exists)\n",
    );

    assert_shell_targets(
        script,
        &[
            "p46_after_case_in_cmdsubst.txt",
            "p46_after_nested_case_in_cmdsubst.txt",
            "p46_after_case_arg.txt",
        ],
    );
}

#[test]
fn test_shell_scan_pass47_pop_subst_frame_linear_perf() {
    // Finding #1: `"<<a " * n + "$()" * n` must pop pending heredocs in O(N), not O(N^2).
    let n = 40_000usize;
    let line = format!("{}{}", "<<a ".repeat(n), "$()".repeat(n));
    let mut state = ShellScanState::new();

    let t0 = Instant::now();
    let (_, segs1) = state.extract_line_segments(&line);
    let elapsed = t0.elapsed();

    assert_eq!(segs1, Vec::new());
    assert!(
        elapsed.as_millis() < 3_000,
        "expected O(N) pop_subst_frame for n={n}, took {elapsed:?}"
    );
}

#[test]
fn test_shell_scan_pass47_heredoc_closer_with_subst() {
    // Finding #4: heredoc delimiter immediately followed by `` ` `` or `)` inside substitutions
    let script = concat!(
        "x=`cat <<'EOF'\n",
        "# claimlock: fake_bt_same_line.txt (exists)\n",
        "EOF`\n",
        "# claimlock: p47_after_bt_same_line.txt (exists)\n",
        "x=$(cat <<'EOF'\n",
        "# claimlock: fake_cmd_same_line.txt (exists)\n",
        "EOF) # claimlock: p47_inline_cmd_same_line.txt (exists)\n",
        "# claimlock: p47_after_cmd_same_line.txt (exists)\n",
        "x=$(cat <<-'EOF'\n",
        "\t# claimlock: fake_tab_same_line.txt (exists)\n",
        "\tEOF)\n",
        "# claimlock: p47_after_tab_same_line.txt (exists)\n",
        "x=$(echo $(cat <<EOF\n",
        "# claimlock: fake_nested_same_line.txt (exists)\n",
        "EOF))\n",
        "# claimlock: p47_after_nested_same_line.txt (exists)\n",
        "x=\"$(cat <<EOF\n",
        "# claimlock: fake_dq_cmd_same_line.txt (exists)\n",
        "EOF)\" # claimlock: p47_after_dq_cmd_same_line.txt (exists)\n",
        "x=`echo \\`cat <<'EOF'\n",
        "# claimlock: fake_nested_bt_same_line.txt (exists)\n",
        "EOF\\`` # claimlock: p47_after_nested_bt_same_line.txt (exists)\n",
        // Top-level heredoc MUST NOT close on `EOF)` or `` EOF` ``
        "cat <<'EOF'\n",
        "EOF)\n",
        "EOF`\n",
        "# claimlock: fake_top_level_not_closed.txt (exists)\n",
        "EOF\n",
        "# claimlock: p47_after_top_level.txt (exists)\n",
    );

    assert_shell_targets(
        script,
        &[
            "p47_after_bt_same_line.txt",
            "p47_inline_cmd_same_line.txt",
            "p47_after_cmd_same_line.txt",
            "p47_after_tab_same_line.txt",
            "p47_after_nested_same_line.txt",
            "p47_after_dq_cmd_same_line.txt",
            "p47_after_nested_bt_same_line.txt",
            "p47_after_top_level.txt",
        ],
    );
}

#[test]
fn test_shell_scan_pass47_ansic_locale_heredocs_and_nested_subshells() {
    // Findings #5, #6, #7
    let script = concat!(
        // #5: ANSI-C heredoc delimiters with `\xHH`, `\NNN`, `\cX`, UTF-8 hex bytes
        "cat <<$'\\x45OF'\n",
        "# claimlock: fake_ansic_hex.txt (exists)\n",
        "EOF\n",
        "# claimlock: p47_after_ansic_hex.txt (exists)\n",
        "cat <<$'\\105OF'\n",
        "# claimlock: fake_ansic_oct.txt (exists)\n",
        "EOF\n",
        "# claimlock: p47_after_ansic_oct.txt (exists)\n",
        "cat <<$'a\\cb'\n",
        "# claimlock: fake_ansic_ctrl.txt (exists)\n",
        "a\x02\n",
        "# claimlock: p47_after_ansic_ctrl.txt (exists)\n",
        "cat <<$'\\xc3\\xa9'\n",
        "# claimlock: fake_ansic_utf8.txt (exists)\n",
        "é\n",
        "# claimlock: p47_after_ansic_utf8.txt (exists)\n",
        // #6: locale-quoted `<<$"..."` heredoc delimiter
        "cat <<$\"EOF\"\n",
        "# claimlock: fake_locale_dq.txt (exists)\n",
        "EOF\n",
        "# claimlock: p47_after_locale_dq.txt (exists)\n",
        // #7: nested subshell comments inside `((` and `$((`, while base-N / `$#` stay arithmetic
        "((echo # claimlock: p47_nested_subshell.txt (exists)\n",
        ") && (echo ok))\n",
        "x=$((echo # claimlock: p47_arith_subst_subshell.txt (exists)\n",
        ") && echo 2)\n",
        "x=$((16#ff + 1)) # claimlock: p47_after_base16.txt (exists)\n",
        "(( 2#101 + 1 )) # claimlock: p47_after_base2.txt (exists)\n",
        "x=$(($# + 1)) # claimlock: p47_after_dollar_hash.txt (exists)\n",
        "x=$((16\\\n",
        "#ff)) # claimlock: p47_after_cont_base16.txt (exists)\n",
    );

    assert_shell_targets(
        script,
        &[
            "p47_after_ansic_hex.txt",
            "p47_after_ansic_oct.txt",
            "p47_after_ansic_ctrl.txt",
            "p47_after_ansic_utf8.txt",
            "p47_after_locale_dq.txt",
            "p47_nested_subshell.txt",
            "p47_arith_subst_subshell.txt",
            "p47_after_base16.txt",
            "p47_after_base2.txt",
            "p47_after_dollar_hash.txt",
            "p47_after_cont_base16.txt",
        ],
    );
}

#[test]
fn test_shell_scan_pass48_scoped_heredocs_and_deferral() {
    // Findings #8 & #9
    let script = concat!(
        // #8 Repro 1: outer heredoc + inner $(... <<INNER) activates INNER before OUTER
        "f <<OUTER \"$(cat <<INNER\n",
        "inner\n",
        "# claimlock: fake_p48_sh8_inner1.txt (exists)\n",
        "INNER\n",
        ")\"\n",
        "outer\n",
        "OUTER\n",
        "# claimlock: p48_sh8_after1.txt (exists)\n",
        // #8 Repro 2: OUTER inside INNER body must not close OUTER early
        "f <<OUTER \"$(cat <<INNER\n",
        "OUTER\n",
        "INNER\n",
        ")\"\n",
        "# claimlock: fake_p48_sh8_outer2.txt (exists)\n",
        "OUTER\n",
        "# claimlock: p48_sh8_after2.txt (exists)\n",
        // #8 Edge case: multiline $(...) with no inner heredoc defers OUTER until ) closes
        "f <<OUTER \"$(echo hi\n",
        "echo bye)\"\n",
        "# claimlock: fake_p48_sh8_outer3.txt (exists)\n",
        "OUTER\n",
        "# claimlock: p48_sh8_after3.txt (exists)\n",
        // #9 Repro 1 & 2: heredoc deferred across multiline ${...}, $((...)), and ((...))
        "f <<EOF ${x:-\n",
        "world\n",
        "}\n",
        "# claimlock: fake_p48_sh9_param_body.txt (exists)\n",
        "EOF\n",
        "# claimlock: p48_sh9_after_param.txt (exists)\n",
        "f <<EOF $((1 +\n",
        "2))\n",
        "body\n",
        "EOF\n",
        "cat <<EOF2\n",
        "# claimlock: fake_p48_sh9_arith_eof2.txt (exists)\n",
        "EOF2\n",
        "# claimlock: p48_sh9_after_arith.txt (exists)\n",
        "cat <<EOF3; ((1 +\n",
        "2))\n",
        "# claimlock: fake_p48_sh9_standalone_arith.txt (exists)\n",
        "EOF3\n",
        "# claimlock: p48_sh9_after_standalone_arith.txt (exists)\n",
    );

    assert_shell_targets(
        script,
        &[
            "p48_sh8_after1.txt",
            "p48_sh8_after2.txt",
            "p48_sh8_after3.txt",
            "p48_sh9_after_param.txt",
            "p48_sh9_after_arith.txt",
            "p48_sh9_after_standalone_arith.txt",
        ],
    );
}

#[test]
fn test_shell_scan_pass48_arith_subshell_and_case_extglob() {
    // Findings #10 & #13
    let script = concat!(
        // #10 Repro: heredoc inside nested subshell $((cat <<EOF ... EOF); echo ok)
        "x=$((cat <<EOF\n",
        "# claimlock: fake_p48_sh10_subshell.txt (exists)\n",
        "EOF\n",
        "); echo ok)\n",
        "# claimlock: p48_sh10_after_subshell.txt (exists)\n",
        // #10 Anti-regressions: multiline arithmetic bit-shift `<<` MUST NOT swallow later lines
        "x=$((a << b\n",
        "+ 1))\n",
        "# claimlock: p48_sh10_after_shift1.txt (exists)\n",
        "x=$((a << b\n",
        "+\n",
        "b\n",
        "))\n",
        "# claimlock: p48_sh10_after_shift2.txt (exists)\n",
        "f <<OUTER $((1 << 2\n",
        "+ 3))\n",
        "# claimlock: fake_p48_sh10_outer_after_shift.txt (exists)\n",
        "OUTER\n",
        "# claimlock: p48_sh10_after_outer_shift.txt (exists)\n",
        // #13 Repro & edge cases: extglob parens in `case` pattern inside `$(...)`
        "setopt KSH_GLOB\n",
        "f=foo\n",
        "x=\"$(case \"$f\" in\n",
        "  @(foo|bar)) echo \" # claimlock: fake_p48_sh13_extglob.txt (exists) \" ;;\n",
        "  (@(a|b)) echo \" # claimlock: fake_p48_sh13_lead_extglob.txt (exists) \" ;;\n",
        "  !(x|+(y|z))|?(w)) echo \" # claimlock: fake_p48_sh13_nested_extglob.txt (exists) \" ;;\n",
        "esac)\"\n",
        "# claimlock: p48_sh13_after_extglob.txt (exists)\n",
    );

    assert_shell_targets(
        script,
        &[
            "p48_sh10_after_subshell.txt",
            "p48_sh10_after_shift1.txt",
            "p48_sh10_after_shift2.txt",
            "p48_sh10_after_outer_shift.txt",
            "p48_sh13_after_extglob.txt",
        ],
    );
}

#[test]
fn test_shell_scan_pass48_arith_heredoc_adversarial_linear() {
    let mut doc = String::new();
    for _ in 0..4_000 {
        doc.push_str("x=$((a << b\n");
    }
    for _ in 0..4_000 {
        doc.push_str("1 + 1\n");
    }
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("adv.sh"), &doc).unwrap();
    let t0 = Instant::now();
    let res = scan_repo_with_limit(dir.path(), &["adv.sh".to_owned()], 1024 * 1024).unwrap();
    let elapsed = t0.elapsed();
    assert_eq!(res.errors, Vec::new());
    assert!(
        elapsed.as_millis() < 3_000,
        "expected O(N) arith heredoc lookahead, took {elapsed:?}"
    );
}

#[test]
fn test_shell_scan_pass49_arith_heredoc_byte_budget_linear_perf() {
    // Finding #3: `((\n` + L * `(1 << EOF\n` + `"a"*S` + `\nEOF\n` + `)`*(L+2) + blank padding
    // must scan in O(N) total bytes (not O(L * S)).
    let l = 2_000usize;
    let s = 200_000usize;
    let mut doc = String::with_capacity(s + l * 14 + 12_000);
    doc.push_str("((\n");
    for _ in 0..l {
        doc.push_str("(1 << EOF\n");
    }
    doc.extend(std::iter::repeat_n('a', s));
    doc.push_str("\nEOF\n");
    doc.extend(std::iter::repeat_n(')', l + 2));
    doc.push('\n');
    doc.extend(std::iter::repeat_n('\n', 10_000));
    doc.push_str("# claimlock: p49_sh3_after_dos.txt (exists)\n");

    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("p49_sh3.sh"), &doc).unwrap();
    let t0 = Instant::now();
    let res =
        scan_repo_with_limit(dir.path(), &["p49_sh3.sh".to_owned()], 8 * 1024 * 1024).unwrap();
    let elapsed = t0.elapsed();
    assert_eq!(res.errors, Vec::new());
    assert_eq!(targets(&res), vec!["p49_sh3_after_dos.txt"]);
    assert!(
        elapsed.as_millis() < 2_000,
        "expected O(N) byte-budgeted arith heredoc lookahead, took {elapsed:?}"
    );

    // Multi-frame adversarial test: many distinct `$((` frames above one long body line
    let mut multi = String::with_capacity(s + 4_000);
    for _ in 0..60 {
        multi.push_str("$((1 << EOF\n");
    }
    multi.extend(std::iter::repeat_n('b', s));
    multi.push_str("\nEOF\n");
    for _ in 0..60 {
        multi.push_str("))\n");
    }
    multi.push_str("# claimlock: p49_sh3_multi_frame.txt (exists)\n");
    fs::write(dir.path().join("p49_sh3_multi.sh"), &multi).unwrap();
    let t1 = Instant::now();
    let res2 = scan_repo_with_limit(
        dir.path(),
        &["p49_sh3_multi.sh".to_owned()],
        8 * 1024 * 1024,
    )
    .unwrap();
    let elapsed2 = t1.elapsed();
    assert_eq!(res2.errors, Vec::new());
    assert_eq!(targets(&res2), vec!["p49_sh3_multi_frame.txt"]);
    assert!(
        elapsed2.as_millis() < 150,
        "expected O(N) global byte budget across nested frames, took {elapsed2:?}"
    );
}

#[test]
fn test_shell_scan_pass49_case_in_cmdsubst_after_func_time_and_coproc() {
    // Finding #9: `case` inside `$(...)` after `f() {`, `f () {`, `f()`, `function f {`,
    // `time`, `time -p`, `coproc`, `coproc NAME {`, and zsh anonymous `() {` must push `Case`.
    let script = concat!(
        // Exact repros from Finding #9
        "x=\"$(f() { case \"$1\" in a) echo 1 ;; esac; }; echo \" # claimlock: fake_p49_sh9_fbrace.txt (exists)\")\"\n",
        "x=\"$(time case a in a) echo ok ;; esac; echo \" # claimlock: fake_p49_sh9_time.txt (exists)\")\"\n",
        // Extended variants
        "x=\"$(time -p case a in a) echo ok ;; esac; echo \" # claimlock: fake_p49_sh9_time_p.txt (exists)\")\"\n",
        "x=\"$(f () { case \"$1\" in a) echo 1 ;; esac; }; echo \" # claimlock: fake_p49_sh9_f_sp_brace.txt (exists)\")\"\n",
        "x=\"$(f() case \"$1\" in a) echo 1 ;; esac; echo \" # claimlock: fake_p49_sh9_f_direct.txt (exists)\")\"\n",
        "x=\"$(function f { case \"$1\" in a) echo 1 ;; esac; }; echo \" # claimlock: fake_p49_sh9_fn_brace.txt (exists)\")\"\n",
        "x=\"$(function f() { case \"$1\" in a) echo 1 ;; esac; }; echo \" # claimlock: fake_p49_sh9_fn_paren.txt (exists)\")\"\n",
        "x=\"$(coproc case a in a) echo ok ;; esac; echo \" # claimlock: fake_p49_sh9_coproc.txt (exists)\")\"\n",
        "x=\"$(coproc MY { case a in a) echo ok ;; esac; }; echo \" # claimlock: fake_p49_sh9_coproc_name.txt (exists)\")\"\n",
        "x=\"$(() { case \"$1\" in a) echo 1 ;; esac; }; echo \" # claimlock: fake_p49_sh9_anon_fn.txt (exists)\")\"\n",
        "x=\"$( () { case \"$1\" in a) echo 1 ;; esac; }; echo \" # claimlock: fake_p49_sh9_anon_fn_sp.txt (exists)\")\"\n",
        // Negative controls: `{`, `time`, `function`, `@()` as plain arguments to `echo` MUST NOT start `case`
        "x=\"$(echo { case)\" # claimlock: p49_sh9_neg_echo_brace.txt (exists)\n",
        "x=\"$(echo time case)\" # claimlock: p49_sh9_neg_echo_time.txt (exists)\n",
        "x=\"$(echo function f { case)\" # claimlock: p49_sh9_neg_echo_func.txt (exists)\n",
        "x=\"$(echo @() case)\" # claimlock: p49_sh9_neg_echo_extglob.txt (exists)\n",
        "# claimlock: p49_sh9_after_all.txt (exists)\n",
    );

    assert_shell_targets(
        script,
        &[
            "p49_sh9_neg_echo_brace.txt",
            "p49_sh9_neg_echo_time.txt",
            "p49_sh9_neg_echo_func.txt",
            "p49_sh9_neg_echo_extglob.txt",
            "p49_sh9_after_all.txt",
        ],
    );
}
