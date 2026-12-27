use std::fmt::Write as _;
use std::time::{Duration, Instant};

use super::*;
use crate::extractors::structured::parse_structured_to_json;
use crate::models::IssueKind;

fn assert_broken_contains(err: &ClaimLockError, expected_substr: &str) {
    assert!(
        matches!(
            err,
            ClaimLockError::TargetResolution {
                kind: IssueKind::Broken,
                detail,
                ..
            } if detail.contains(expected_substr)
        ),
        "expected Broken error containing {expected_substr:?}, got {err:?}"
    );
}

#[test]
fn test_prescan_yaml_rejects_2mib_deep_flow_500k_block_lines_and_plain_quote_bypass() {
    // Arrange: 2 MiB YAML `"["*1M + "]"*1M`
    let deep_flow = format!("{}{}", "[".repeat(1_000_000), "]".repeat(1_000_000));

    // Arrange: 500k-line block-style sequence `- 1\n` and mapping `k: 1\n`
    let block_seq_500k = "- 1\n".repeat(500_000);
    let block_map_500k = "k: 1\n".repeat(500_000);

    // Arrange: inline nested sequence `- - - ...` (> MAX_STRUCTURED_DEPTH on one line)
    let inline_deep_seq = format!("{}1\n", "- ".repeat(MAX_STRUCTURED_DEPTH + 4));

    // Arrange: apostrophe inside plain scalar must NOT swallow subsequent flow bomb
    let plain_apostrophe_bypass = format!(
        "msg: don't\nattack: {}{}\n",
        "[".repeat(200),
        "]".repeat(200)
    );
    let colon_quote_bypass = format!("msg: x:'\nattack: {}{}\n", "[".repeat(200), "]".repeat(200));
    let root_indent0_bypass = format!("|\n{}{}\n", "[".repeat(200), "]".repeat(200));
    let wide_blank_bypass = format!(
        "k: |\n          \n  {}{}\n",
        "[".repeat(200),
        "]".repeat(200)
    );

    // Act
    let start = Instant::now();
    let deep_flow_err = prescan_yaml_bounds(&deep_flow, "deep.yaml").unwrap_err();
    let block_seq_err = prescan_yaml_bounds(&block_seq_500k, "seq.yaml").unwrap_err();
    let block_map_err = prescan_yaml_bounds(&block_map_500k, "map.yaml").unwrap_err();
    let inline_seq_err = prescan_yaml_bounds(&inline_deep_seq, "inline_seq.yaml").unwrap_err();
    let apostrophe_err =
        prescan_yaml_bounds(&plain_apostrophe_bypass, "apostrophe.yaml").unwrap_err();
    let colon_quote_err = prescan_yaml_bounds(&colon_quote_bypass, "colon_quote.yaml").unwrap_err();
    let root_indent0_err = prescan_yaml_bounds(&root_indent0_bypass, "root0.yaml").unwrap_err();
    let wide_blank_err = prescan_yaml_bounds(&wide_blank_bypass, "wide_blank.yaml").unwrap_err();
    let elapsed = start.elapsed();

    // Assert
    assert_broken_contains(&deep_flow_err, "YAML nesting depth exceeds limit");
    assert_broken_contains(&block_seq_err, "maximum node count");
    assert_broken_contains(&block_map_err, "maximum node count");
    assert_broken_contains(&inline_seq_err, "YAML nesting depth exceeds limit");
    assert_broken_contains(&apostrophe_err, "YAML nesting depth exceeds limit");
    assert_broken_contains(&colon_quote_err, "YAML nesting depth exceeds limit");
    assert_broken_contains(&root_indent0_err, "YAML nesting depth exceeds limit");
    assert_broken_contains(&wide_blank_err, "YAML nesting depth exceeds limit");
    assert!(
        elapsed < Duration::from_millis(150),
        "YAML prescan took too long: {elapsed:?}"
    );
}

#[test]
fn test_prescan_yaml_allows_tricky_valid_block_scalars_quotes_comments_merges_and_plain_scalars() {
    // Arrange: 200 `[` inside every YAML escaping/quoting/block-scalar/comment construct
    let brackets = "[".repeat(200);
    let mut intervals = String::new();
    for idx in 0..160 {
        writeln!(intervals, "  i{idx}: interval [0, 10)").unwrap();
    }
    let tricky_yaml = format!(
        concat!(
            "# leading comment {b}\n",
            "defaults: &def\n",
            "  retries: 3\n",
            "  note: don't break on https://example.com:8080/p#frag\n",
            "service:\n",
            "  <<: *def\n",
            "  literal: |\n",
            "    {b}\n",
            "\n",
            "    - fake: seq\n",
            "  folded: >+2 # header comment\n",
            "    {b}\n",
            "  stripped: |-2\n",
            "    {b}\n",
            "  reordered: |2- # chomp after indent\n",
            "    {b}\n",
            "  anchored: &blk !custom |\n",
            "    {b}\n",
            "  empty_block: |\n",
            "  single_quoted: 'escaped '' {b} '''\n",
            "  double_quoted: \"escaped \\\" {b} \\\\\"\n",
            "  json_flow: {{\"k\":\"{b}\",\"s\":'{b}'}}\n",
            "  \"quoted_key\": \"{b}\"\n",
            "  seq_blocks:\n",
            "    - |\n",
            "      {b}\n",
            "    - nested: |2\n",
            "        {b}\n",
            "      sibling: ok\n",
            "  plain_ops: a | b > c\n",
            "intervals:\n",
            "{intervals}",
        ),
        b = brackets,
        intervals = intervals,
    );

    // Arrange: root-level block scalar indented by 2 spaces (libyaml requires indent >= 1)
    let root_block_yaml = format!("|\n  {brackets}\n");

    // Act & Assert: both prescan and full parse succeed with zero false positives
    prescan_yaml_bounds(&tricky_yaml, "tricky.yaml").unwrap();
    let (parsed, _) = parse_structured_to_json(&tricky_yaml, "tricky.yaml", "tricky.yaml").unwrap();
    assert_eq!(parsed["service"]["retries"], 3);
    assert_eq!(
        parsed["service"]["note"],
        "don't break on https://example.com:8080/p#frag"
    );
    assert!(
        parsed["service"]["literal"]
            .as_str()
            .unwrap()
            .contains(&brackets)
    );
    assert_eq!(parsed["service"]["empty_block"], "");
    assert_eq!(parsed["service"]["quoted_key"], brackets);
    assert_eq!(parsed["service"]["json_flow"]["k"], brackets);
    assert_eq!(parsed["service"]["seq_blocks"][1]["sibling"], "ok");
    assert_eq!(parsed["intervals"]["i159"], "interval [0, 10)");

    prescan_yaml_bounds(&root_block_yaml, "root_block.yaml").unwrap();
    let (parsed_root, _) =
        parse_structured_to_json(&root_block_yaml, "root_block.yaml", "root_block.yaml").unwrap();
    assert_eq!(parsed_root, format!("{brackets}\n"));
}

#[test]
fn test_prescan_yaml_handles_plain_quotes_multiline_continuations_block_indent_and_explicit_keys() {
    // Arrange: Pass 8 #2a/#2b valid inputs that previously caused false positives
    let brackets_130 = "[".repeat(130);
    let mid_plain_quote_valid = format!("a: say \"hi\nb: \"\n  {brackets_130}\"\n");
    let multiline_flow_chars_valid = format!("a: hello\n  {brackets_130}\n");
    let multiline_dashes_valid = format!("a: hello\n  {}x\n", "- ".repeat(130));

    // Arrange: Pass 8 #2a/#2b/#2c/#2d adversarial bypass payloads
    let mut flow_350k = String::with_capacity(700_016);
    flow_350k.push('[');
    for idx in 0..350_000 {
        if idx > 0 {
            flow_350k.push(',');
        }
        flow_350k.push('1');
    }
    flow_350k.push(']');

    let plain_quote_bypass = format!("a: x \"\nb: {flow_350k}\n");
    let multiline_pipe_bypass = format!("root:\n  a: hello\n    |\n  b: {flow_350k}\n");
    let explicit_indent_cont_bypass =
        format!("root:\n    a:\n      |2\n      x\n    b: {flow_350k}\n");
    let explicit_key_count_bypass = "? 1\n".repeat(350_000);
    let explicit_key_depth_bypass = format!("{}1\n", "? ".repeat(MAX_STRUCTURED_DEPTH + 4));

    // Act & Assert: valid inputs pass BOTH prescan and full serde_yaml_ng parse
    prescan_yaml_bounds(&mid_plain_quote_valid, "mid_quote.yaml").unwrap();
    let (parsed_quote, _) =
        parse_structured_to_json(&mid_plain_quote_valid, "mid_quote.yaml", "mid_quote.yaml")
            .unwrap();
    assert_eq!(parsed_quote["a"], "say \"hi");
    assert_eq!(parsed_quote["b"], format!(" {brackets_130}"));

    prescan_yaml_bounds(&multiline_flow_chars_valid, "ml_brackets.yaml").unwrap();
    let (parsed_ml_b, _) = parse_structured_to_json(
        &multiline_flow_chars_valid,
        "ml_brackets.yaml",
        "ml_brackets.yaml",
    )
    .unwrap();
    assert_eq!(parsed_ml_b["a"], format!("hello {brackets_130}"));

    prescan_yaml_bounds(&multiline_dashes_valid, "ml_dashes.yaml").unwrap();
    let (parsed_ml_d, _) =
        parse_structured_to_json(&multiline_dashes_valid, "ml_dashes.yaml", "ml_dashes.yaml")
            .unwrap();
    assert_eq!(parsed_ml_d["a"], format!("hello {}x", "- ".repeat(130)));

    // Act & Assert: all 5 bypass vectors are rejected fast by prescan
    let start = Instant::now();
    let quote_err = prescan_yaml_bounds(&plain_quote_bypass, "2a.yaml").unwrap_err();
    let pipe_err = prescan_yaml_bounds(&multiline_pipe_bypass, "2b.yaml").unwrap_err();
    let indent_err = prescan_yaml_bounds(&explicit_indent_cont_bypass, "2c.yaml").unwrap_err();
    let key_count_err = prescan_yaml_bounds(&explicit_key_count_bypass, "2d_cnt.yaml").unwrap_err();
    let key_depth_err = prescan_yaml_bounds(&explicit_key_depth_bypass, "2d_dep.yaml").unwrap_err();
    let elapsed = start.elapsed();

    assert_broken_contains(&quote_err, "maximum node count");
    assert_broken_contains(&pipe_err, "maximum node count");
    assert_broken_contains(&indent_err, "maximum node count");
    assert_broken_contains(&key_count_err, "maximum node count");
    assert_broken_contains(&key_depth_err, "YAML nesting depth exceeds limit");
    assert!(
        elapsed < Duration::from_millis(200),
        "Pass 8 YAML bypass checks took too long: {elapsed:?}"
    );
}

#[test]
fn test_prescan_yaml_unicode_breaks_directives_zero_indent_seq_and_exact_depth_parity() {
    // Arrange: CR-only and Unicode NEL line breaks, directives, zero-indent seq, multiline explicit key
    let cr_and_nel_valid = "a: 1\rb: 2\u{0085}c: 3\r\n";
    let cr_attack = format!("a: 1\rb: {}{}\r", "[".repeat(200), "]".repeat(200));
    let directive_doc = "%YAML 1.1\n---\na:\n- x\n- y\n...\n";
    let explicit_multiline = "? a\n  b\n: c\n";
    let ml_comment = "a: hello\n  world # trailing comment\nb: 1\n";
    let invalid_ml_colon = "a: hello\n  b: 1\n";

    let exact_depth_flow = format!(
        "{}1{}",
        "[".repeat(MAX_STRUCTURED_DEPTH),
        "]".repeat(MAX_STRUCTURED_DEPTH)
    );
    let mut deep_block_map = String::new();
    for lvl in 0..=MAX_STRUCTURED_DEPTH {
        writeln!(deep_block_map, "{}k{lvl}:", "  ".repeat(lvl)).unwrap();
    }
    writeln!(deep_block_map, "{}1", "  ".repeat(MAX_STRUCTURED_DEPTH + 1)).unwrap();

    // Act & Assert: valid edge cases
    prescan_yaml_bounds(cr_and_nel_valid, "breaks.yaml").unwrap();
    let (parsed_breaks, _) =
        parse_structured_to_json(cr_and_nel_valid, "breaks.yaml", "breaks.yaml").unwrap();
    assert_eq!(parsed_breaks["a"], 1);
    assert_eq!(parsed_breaks["b"], 2);
    assert_eq!(parsed_breaks["c"], 3);

    prescan_yaml_bounds(directive_doc, "dir.yaml").unwrap();
    let (parsed_dir, _) = parse_structured_to_json(directive_doc, "dir.yaml", "dir.yaml").unwrap();
    assert_eq!(parsed_dir["a"][0], "x");
    assert_eq!(parsed_dir["a"][1], "y");

    prescan_yaml_bounds(explicit_multiline, "explicit.yaml").unwrap();
    let (parsed_exp, _) =
        parse_structured_to_json(explicit_multiline, "explicit.yaml", "explicit.yaml").unwrap();
    assert_eq!(parsed_exp["a b"], "c");

    prescan_yaml_bounds(ml_comment, "ml_comment.yaml").unwrap();
    let (parsed_mlc, _) =
        parse_structured_to_json(ml_comment, "ml_comment.yaml", "ml_comment.yaml").unwrap();
    assert_eq!(parsed_mlc["a"], "hello world");
    assert_eq!(parsed_mlc["b"], 1);

    prescan_yaml_bounds(&exact_depth_flow, "exact.yaml").unwrap();
    parse_structured_to_json(&exact_depth_flow, "exact.yaml", "exact.yaml").unwrap();

    // Act & Assert: attacks and scanner-error handoff
    let cr_err = prescan_yaml_bounds(&cr_attack, "cr_attack.yaml").unwrap_err();
    assert_broken_contains(&cr_err, "YAML nesting depth exceeds limit");

    let deep_map_err = prescan_yaml_bounds(&deep_block_map, "deep_map.yaml").unwrap_err();
    assert_broken_contains(&deep_map_err, "YAML nesting depth exceeds limit");

    // Guaranteed libyaml scanner error stops prescan cleanly and lets serde_yaml_ng report invalid YAML
    prescan_yaml_bounds(invalid_ml_colon, "invalid.yaml").unwrap();
    let invalid_err =
        parse_structured_to_json(invalid_ml_colon, "invalid.yaml", "invalid.yaml").unwrap_err();
    assert_broken_contains(&invalid_err, "invalid YAML");
}

#[test]
fn test_prescan_yaml_tracks_utf8_bom_column_for_leading_double_and_midstream_boms() {
    // Arrange: standard YAML 1.2 files prefixed with a UTF-8 BOM plus double/triple/midstream BOMs
    let standard_bom_map = "\u{FEFF}a: 1\nb: 2\n";
    let standard_bom_doc = "\u{FEFF}---\na: 1\n";
    let leading_bom_col1 = "\u{FEFF}a: 1\n b: 2\n";
    let double_bom_valid = "\u{FEFF}\u{FEFF}a: 1\n b: 2\n";
    let triple_bom_valid = "\u{FEFF}\u{FEFF}\u{FEFF}a: 1\n b: 2\n";
    let midstream_bom_valid = "a:\n\u{FEFF}x\nb: 1\n";

    // Arrange: adversarial BOM column-desync bypass payloads
    let leading_bom_depth = format!("\u{FEFF}a: 1\n b: {}{}\n", "[".repeat(200), "]".repeat(200));
    let double_bom_nodes = format!("\u{FEFF}\u{FEFF}a: 1\n b:\n{}", "- 1\n".repeat(350_000));
    let midstream_bom_depth = format!(
        "a:\n\u{FEFF}x\nb: {}{}\n",
        "[".repeat(40_000),
        "]".repeat(40_000)
    );
    let midstream_bom_nodes = format!("a:\n\u{FEFF}x\nb:\n{}", "- 1\n".repeat(350_000));

    // Act & Assert: standard leading-BOM YAML 1.2 parses cleanly after single-BOM stripping
    let (p_std, _) = parse_structured_to_json(standard_bom_map, "std.yaml", "std.yaml").unwrap();
    assert_eq!(p_std["a"], 1);
    assert_eq!(p_std["b"], 2);
    let (p_doc, _) = parse_structured_to_json(standard_bom_doc, "doc.yaml", "doc.yaml").unwrap();
    assert_eq!(p_doc["a"], 1);

    // Direct prescan still tracks raw libyaml BOM col-1 parity, and multi/midstream BOMs match
    prescan_yaml_bounds(leading_bom_col1, "bom1.yaml").unwrap();
    prescan_yaml_bounds(double_bom_valid, "bom2.yaml").unwrap();
    let (p2, _) = parse_structured_to_json(double_bom_valid, "bom2.yaml", "bom2.yaml").unwrap();
    assert_eq!(p2["a"], 1);
    assert_eq!(p2["b"], 2);

    let (p2b, _) = parse_structured_to_json(triple_bom_valid, "bom3.yaml", "bom3.yaml").unwrap();
    assert_eq!(p2b["\u{FEFF}a"], 1);
    assert_eq!(p2b["b"], 2);

    prescan_yaml_bounds(midstream_bom_valid, "bom_mid.yaml").unwrap();
    let (p3, _) =
        parse_structured_to_json(midstream_bom_valid, "bom_mid.yaml", "bom_mid.yaml").unwrap();
    assert_eq!(p3["a"], "x");
    assert_eq!(p3["b"], 1);

    // Act & Assert: all BOM column-desync bypasses are rejected fast
    let start = Instant::now();
    let e1 = prescan_yaml_bounds(&leading_bom_depth, "bom1_attack.yaml").unwrap_err();
    let e2 = prescan_yaml_bounds(&double_bom_nodes, "bom2_attack.yaml").unwrap_err();
    let e3 = prescan_yaml_bounds(&midstream_bom_depth, "bom_mid_depth.yaml").unwrap_err();
    let e4 = prescan_yaml_bounds(&midstream_bom_nodes, "bom_mid_nodes.yaml").unwrap_err();
    let elapsed = start.elapsed();

    assert_broken_contains(&e1, "YAML nesting depth exceeds limit");
    assert_broken_contains(&e2, "maximum node count");
    assert_broken_contains(&e3, "YAML nesting depth exceeds limit");
    assert_broken_contains(&e4, "maximum node count");
    assert!(
        elapsed < Duration::from_millis(100),
        "YAML BOM bypass checks took too long: {elapsed:?}"
    );

    // Single leading BOM + `%YAML` + deep flow is caught by prescan; double BOM fails in serde_yaml_ng
    let bom_directive = format!("\u{FEFF}%YAML 1.2\n---\n{}", "[".repeat(100_000));
    let bom_dir_err =
        parse_structured_to_json(&bom_directive, "bom_dir.yaml", "bom_dir.yaml").unwrap_err();
    assert_broken_contains(&bom_dir_err, "YAML nesting depth exceeds limit");
    let dbl_bom_dir = format!("\u{FEFF}\u{FEFF}%YAML 1.2\n---\n{}", "[".repeat(100_000));
    let dbl_err =
        parse_structured_to_json(&dbl_bom_dir, "bom_dir2.yaml", "bom_dir2.yaml").unwrap_err();
    assert_broken_contains(&dbl_err, "invalid YAML");
}

#[test]
fn test_prescan_yaml_rejects_percent_encoded_overwide_int_tag_overflow_and_tagged_parent_quoted_merge()
 {
    // Arrange (S1, S2, S3)
    let verbatim_pct = "verb: !<%21foo> 340282366920938463463374607431768211457\n";
    let directive_pct = "%TAG !e! %21\n---\nverb: !e!foo 340282366920938463463374607431768211457\n";
    let mut many_tags = String::new();
    for i in 0..128 {
        writeln!(many_tags, "%TAG !a{i}! tag:example.com,2000:").unwrap();
    }
    many_tags.push_str("%TAG !! !\n---\nverb: !!foo 340282366920938463463374607431768211457\n");
    let tagged_map_single_quoted_merge = "base: &b {x: 1}\nc: !foo\n  '<<': {x: 2}\nd:\n  <<: *b\n";
    let tagged_map_double_quoted_merge =
        "base: &b {x: 1}\nc: !foo\n  \"<<\": {x: 2}\nd:\n  <<: *b\n";

    // Act & Assert (S1)
    let e_verb = parse_structured_to_json(verbatim_pct, "s1a.yaml", "s1a.yaml").unwrap_err();
    let e_dir = parse_structured_to_json(directive_pct, "s1b.yaml", "s1b.yaml").unwrap_err();
    assert_broken_contains(&e_verb, "128-bit");
    assert_broken_contains(&e_dir, "128-bit");

    // Act & Assert (S2)
    let e_ovf = parse_structured_to_json(&many_tags, "s2.yaml", "s2.yaml").unwrap_err();
    assert_broken_contains(&e_ovf, "%TAG directive count exceeds limit");

    // Act & Assert (S3)
    let single_err =
        parse_structured_to_json(tagged_map_single_quoted_merge, "s3a.yaml", "s3a.yaml")
            .unwrap_err();
    let double_err =
        parse_structured_to_json(tagged_map_double_quoted_merge, "s3b.yaml", "s3b.yaml")
            .unwrap_err();
    assert_broken_contains(&single_err, "mixes plain '<<'");
    assert_broken_contains(&double_err, "mixes plain '<<'");
}

#[test]
fn test_prescan_yaml_blocks_tag_amplification_nul_invalid_utf8_and_flow_explicit_key_tags() {
    // Arrange (Pass 35 #2, #6, #7, #8)
    let huge_prefix = "a".repeat(4_000);
    let mut amp_doc = format!("%TAG !a! tag:example.com,2000:{huge_prefix}/\n---\n[");
    for i in 0..2_000 {
        if i > 0 {
            amp_doc.push(',');
        }
        amp_doc.push_str("!a!x 1");
    }
    amp_doc.push_str("]\n");

    let nul_int = "k: !!str%00x 340282366920938463463374607431768211457\n";
    let invalid_utf8_tag = "k: !%C0%AF 1\n";
    let flow_explicit_str_merge = "base: &b {x: 1}\nc: { ? !!str\n <<: *b }\n";
    let flow_explicit_merge_tag = "base: &b {x: 1}\nc: { ? !!merge\n \"<<\": *b }\n";
    let flow_explicit_str_mixed = "base: &b {x: 1}\nc: { ? !!str\n <<: *b }\nd: { <<: *b }\n";

    // Act & Assert (#2: cumulative expanded tag bytes fail closed fast)
    let start = Instant::now();
    let amp_err = prescan_yaml_bounds_checked(&amp_doc, "amp.yaml", true).unwrap_err();
    assert_broken_contains(&amp_err, "expanded tag");
    assert!(
        start.elapsed() < Duration::from_millis(500),
        "tag expansion check was too slow: {:?}",
        start.elapsed()
    );

    // Act & Assert (#6, #8: NUL and invalid UTF-8 fail closed)
    let nul_err = parse_structured_to_json(nul_int, "nul.yaml", "nul.yaml").unwrap_err();
    assert_broken_contains(&nul_err, "NUL byte");
    let utf8_err =
        parse_structured_to_json(invalid_utf8_tag, "utf8.yaml", "utf8.yaml").unwrap_err();
    assert_broken_contains(&utf8_err, "invalid UTF-8");

    // Act & Assert (#7: flow-mapping explicit key preserves tag across newline)
    let (flow_str, _) =
        parse_structured_to_json(flow_explicit_str_merge, "flow_str.yaml", "flow_str.yaml")
            .unwrap();
    assert_eq!(flow_str["c"]["<<"]["x"], 1);
    assert!(flow_str["c"].get("x").is_none());
    let (flow_merge, _) = parse_structured_to_json(
        flow_explicit_merge_tag,
        "flow_merge.yaml",
        "flow_merge.yaml",
    )
    .unwrap();
    assert_eq!(flow_merge["c"]["x"], 1);
    assert!(flow_merge["c"].get("<<").is_none());
    let flow_mixed = parse_structured_to_json(
        flow_explicit_str_mixed,
        "flow_mixed.yaml",
        "flow_mixed.yaml",
    )
    .unwrap_err();
    assert_broken_contains(&flow_mixed, "mixes plain '<<'");
}

#[test]
fn test_prescan_yaml_classifies_block_scalar_merge_key_at_eof_without_trailing_newline() {
    // Arrange (Pass 37 #32): clip (`|`) and keep (`|+`) block-scalar key `"<<"` at EOF without `\n`
    let clip_eof = "base: &b\n  x: 1\ntarget:\n  <<: *b\nother:\n  ? |\n    <<";
    let keep_eof = "base: &b\n  x: 1\ntarget:\n  <<: *b\nother:\n  ? |+\n    <<";
    let clip_with_nl = "base: &b\n  x: 1\ntarget:\n  <<: *b\nother:\n  ? |\n    <<\n  : 1\n";

    // Act & Assert: EOF block-scalar `"<<"` has no trailing newline, so it collides with plain `<<`
    let e_clip = parse_structured_to_json(clip_eof, "clip_eof.yaml", "clip_eof.yaml").unwrap_err();
    let e_keep = parse_structured_to_json(keep_eof, "keep_eof.yaml", "keep_eof.yaml").unwrap_err();
    assert_broken_contains(&e_clip, "mixes plain '<<'");
    assert_broken_contains(&e_keep, "mixes plain '<<'");

    // With trailing newline, clip value is `"<<\n"` (not `"<<"`), so no mixed merge error
    let (ok_val, _) =
        parse_structured_to_json(clip_with_nl, "clip_nl.yaml", "clip_nl.yaml").unwrap();
    assert_eq!(ok_val["target"]["x"], 1);
    assert_eq!(ok_val["other"]["<<\n"], 1);
}

#[test]
fn test_prescan_yaml_allows_anchored_value_merge_literal_while_blocking_alias_key_mix() {
    // Arrange (Pass 38 #11): anchored non-key `"<<"` value must NOT fail as mixed merge key,
    // while using that anchor via alias `*a:` in key position MUST still fail closed.
    let valid_anchored_val = concat!(
        "base: &b\n",
        "  x: 1\n",
        "target:\n",
        "  <<: *b\n",
        "other:\n",
        "  val: &a \"<<\"\n",
        "  blk: &c |-\n",
        "    <<\n",
    );
    let alias_key_mix = concat!(
        "base: &b\n",
        "  x: 1\n",
        "k: &a \"<<\"\n",
        "target:\n",
        "  <<: *b\n",
        "other:\n",
        "  *a: *b\n",
    );

    // Act & Assert
    let (parsed, _) = parse_structured_to_json(valid_anchored_val, "ok.yaml", "ok.yaml").unwrap();
    assert_eq!(parsed["target"]["x"], 1);
    assert_eq!(parsed["other"]["val"], "<<");
    assert_eq!(parsed["other"]["blk"], "<<");

    let err = parse_structured_to_json(alias_key_mix, "mix.yaml", "mix.yaml").unwrap_err();
    assert_broken_contains(&err, "mixes plain '<<'");
}

#[test]
fn test_prescan_yaml_pass39_flow_seq_adjacent_colon_alias() {
    // Arrange (#6): alias key with adjacent `:` inside flow sequence `[ *k:*base ]` / `[ *k: ]`
    let flow_seq_plain_merge = concat!(
        "base: &base\n",
        "  x: 1\n",
        "k: &k <<\n",
        "items: [*k:*base]\n",
    );
    let flow_seq_quoted_mix = concat!(
        "base: &base\n",
        "  x: 1\n",
        "k: &k \"<<\"\n",
        "plain: { <<: *base }\n",
        "items: [*k:*base]\n",
    );
    let flow_seq_quoted_empty_val_mix = concat!(
        "base: &base\n",
        "  x: 1\n",
        "k: &k \"<<\"\n",
        "plain: { <<: *base }\n",
        "items: [*k:]\n",
    );

    // Act & Assert (#6)
    let (merged, _) = parse_structured_to_json(flow_seq_plain_merge, "f6.yaml", "f6.yaml").unwrap();
    assert_eq!(merged["items"][0]["x"], 1);
    assert!(merged["items"][0].get("<<").is_none());

    let mix_err1 =
        parse_structured_to_json(flow_seq_quoted_mix, "f6m1.yaml", "f6m1.yaml").unwrap_err();
    assert_broken_contains(&mix_err1, "mixes plain '<<'");
    let mix_err2 =
        parse_structured_to_json(flow_seq_quoted_empty_val_mix, "f6m2.yaml", "f6m2.yaml")
            .unwrap_err();
    assert_broken_contains(&mix_err2, "mixes plain '<<'");
}

#[test]
fn test_prescan_yaml_pass39_redefined_and_overwritten_merge_anchors() {
    // Arrange (#9): redefining `&m` to sequence, mapping, null/empty scalar, directive, dedent,
    // or overwriting pending anchor drops prior `"<<"` binding so `*m` is never stale.
    let redef_empty_before_key = concat!(
        "base: &b { x: 1 }\n",
        "a: &m \"<<\"\n",
        "b: &m\n",
        "c: \"<<\"\n",
        "ok: { <<: *b }\n",
        "check: { *m: 1 }\n",
    );
    let redef_block_map_first_key = concat!(
        "a: &m <<\n",
        "b: &m\n",
        "  \"<<\": 1\n",
        "target:\n",
        "  *m: 1\n",
    );
    let redef_seq_and_map = concat!(
        "a: &m \"<<\"\n",
        "b: &m [1, 2]\n",
        "c: &n \"<<\"\n",
        "d: &n\n",
        "  \"<<\": 1\n",
        "target:\n",
        "  *m: 1\n",
    );
    let redef_null_and_overwrite = concat!(
        "a: &m \"<<\"\n",
        "b: &m ~\n",
        "c: &p \"<<\"\n",
        "d: &p &q \"<<\"\n",
        "target:\n",
        "  *m: 1\n",
        "  *p: 2\n",
    );
    let redef_dedent_block_merge = concat!(
        "base: &b { x: 1 }\n",
        "a: &m \"<<\"\n",
        "wrap:\n",
        "  inner: &m\n",
        "other: <<\n",
        "target: { *m: 1 }\n",
    );

    // Act & Assert (#9)
    let (parsed_empty, _) =
        parse_structured_to_json(redef_empty_before_key, "e.yaml", "e.yaml").unwrap();
    assert_eq!(parsed_empty["ok"]["x"], 1);
    assert_eq!(parsed_empty["check"]["$yaml_null"], 1);

    let flags_block_map =
        prescan_yaml_bounds_checked(redef_block_map_first_key, "bm.yaml", false).unwrap();
    assert!(!flags_block_map.has_plain_merge_key);
    assert!(flags_block_map.has_non_plain_merge_key);

    let flags_seq_map = prescan_yaml_bounds_checked(redef_seq_and_map, "sm.yaml", false).unwrap();
    assert!(!flags_seq_map.has_plain_merge_key);
    assert!(flags_seq_map.has_non_plain_merge_key);

    let (parsed_dedent, _) =
        parse_structured_to_json(redef_dedent_block_merge, "d.yaml", "d.yaml").unwrap();
    assert_eq!(parsed_dedent["target"]["$yaml_null"], 1);

    let flags_null =
        prescan_yaml_bounds_checked(redef_null_and_overwrite, "no.yaml", false).unwrap();
    assert!(!flags_null.has_plain_merge_key);
    assert!(!flags_null.has_non_plain_merge_key);

    let flags_dir =
        prescan_yaml_bounds_checked("%YAML 1.2\n---\na: &m \"<<\"\nb: &m\n", "dir.yaml", false)
            .unwrap();
    assert!(!flags_dir.has_plain_merge_key);
    assert!(!flags_dir.has_non_plain_merge_key);

    let pending_overwrite =
        "base: &b { x: 1 }\na: &p \"<<\"\nb: &p &q <<\nplain: { <<: *b }\nkeep: { *p: 1 }\n";
    let flags_ow = prescan_yaml_bounds_checked(pending_overwrite, "ow.yaml", false).unwrap();
    assert!(flags_ow.has_plain_merge_key);
    assert!(!flags_ow.has_non_plain_merge_key);
}
