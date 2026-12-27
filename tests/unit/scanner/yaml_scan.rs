use super::*;

#[test]
fn test_yaml_scan_block_scalar_headers_sequence_mapping_and_explicit_keys() {
    // Arrange & Act & Assert: basic headers
    assert_eq!(
        parse_yaml_block_scalar_header("script: |"),
        Some(ActiveMultiline::YamlBlockScalar {
            parent_indent: 0,
            block_indent: None,
            max_blank_spaces: 0,
        })
    );
    assert_eq!(
        parse_yaml_block_scalar_header("  - >2- "),
        Some(ActiveMultiline::YamlBlockScalar {
            parent_indent: 2,
            block_indent: Some(4),
            max_blank_spaces: 0,
        })
    );
    assert!(parse_yaml_block_scalar_header("a | b").is_none());

    // Pass 43 anchor/tag headers
    for (header, expected) in [
        ("tpl: &tpl |", true),
        ("  - &anc1 |", true),
        ("k: &anc !!str |", true),
        ("k: !!str &anc >2-", true),
        ("k: &anc plain", false),
    ] {
        assert_eq!(
            parse_yaml_block_scalar_header(header).is_some(),
            expected,
            "{header}"
        );
    }

    // Pass 44 #17: `- &anc a: |2` and `- !str a: |2` roll parent_indent to key column (2 / 4),
    // while `- &anc |2` and `- !str |2` preserve the sequence-dash column (0).
    assert_eq!(
        parse_yaml_block_scalar_header("- &anc a: |2"),
        Some(ActiveMultiline::YamlBlockScalar {
            parent_indent: 2,
            block_indent: Some(4),
            max_blank_spaces: 0,
        })
    );
    assert_eq!(
        parse_yaml_block_scalar_header("- !str a: |2"),
        Some(ActiveMultiline::YamlBlockScalar {
            parent_indent: 2,
            block_indent: Some(4),
            max_blank_spaces: 0,
        })
    );
    assert_eq!(
        parse_yaml_block_scalar_header("  - &anc a: |2"),
        Some(ActiveMultiline::YamlBlockScalar {
            parent_indent: 4,
            block_indent: Some(6),
            max_blank_spaces: 0,
        })
    );
    assert_eq!(
        parse_yaml_block_scalar_header("- &anc |2"),
        Some(ActiveMultiline::YamlBlockScalar {
            parent_indent: 0,
            block_indent: Some(2),
            max_blank_spaces: 0,
        })
    );
    assert_eq!(
        parse_yaml_block_scalar_header("- !str |2"),
        Some(ActiveMultiline::YamlBlockScalar {
            parent_indent: 0,
            block_indent: Some(2),
            max_blank_spaces: 0,
        })
    );
}

#[test]
fn test_yaml_scan_explicit_key_block_scalars() {
    // Pass 44 #18.2: explicit-key block scalars (`? |`, `? >`, `? &anc |`, `- ? &anc >2-`)
    assert_eq!(
        parse_yaml_block_scalar_header("? |"),
        Some(ActiveMultiline::YamlBlockScalar {
            parent_indent: 0,
            block_indent: None,
            max_blank_spaces: 0,
        })
    );
    assert_eq!(
        parse_yaml_block_scalar_header("  ? >"),
        Some(ActiveMultiline::YamlBlockScalar {
            parent_indent: 2,
            block_indent: None,
            max_blank_spaces: 0,
        })
    );
    assert_eq!(
        parse_yaml_block_scalar_header("? &anc |"),
        Some(ActiveMultiline::YamlBlockScalar {
            parent_indent: 0,
            block_indent: None,
            max_blank_spaces: 0,
        })
    );
    assert_eq!(
        parse_yaml_block_scalar_header("  - ? &anc >2-"),
        Some(ActiveMultiline::YamlBlockScalar {
            parent_indent: 4,
            block_indent: Some(6),
            max_blank_spaces: 0,
        })
    );
}

#[test]
fn test_yaml_scan_multiline_property_headers_preserve_parent_indent() {
    // Pass 44 #18.3: `a: &anc\n  |` and `  a: !!str\n    &anc\n    |2`
    let mut state = YamlScanState::new();
    let ns = YamlLineCtx::at_node_start_ctx();
    assert_eq!(state.finish_line("a: &anc", false, ns, false), None);
    assert_eq!(
        state.finish_line("  |", false, ns, false),
        Some(ActiveMultiline::YamlBlockScalar {
            parent_indent: 0,
            block_indent: None,
            max_blank_spaces: 0,
        })
    );

    let mut state2 = YamlScanState::new();
    assert_eq!(state2.finish_line("  a: !!str", false, ns, false), None);
    // Blank/comment-only line and chained property-only line keep pending parent indent = 2.
    assert_eq!(state2.finish_line("    ", false, ns, false), None);
    assert_eq!(state2.finish_line("    &anc", false, ns, false), None);
    assert_eq!(
        state2.finish_line("    |2", false, ns, false),
        Some(ActiveMultiline::YamlBlockScalar {
            parent_indent: 2,
            block_indent: Some(4),
            max_blank_spaces: 0,
        })
    );

    // Dedented `|` at same indent as `a:` does NOT enter block scalar.
    let mut state3 = YamlScanState::new();
    assert_eq!(state3.finish_line("  a: &anc", false, ns, false), None);
    assert_eq!(state3.finish_line("  |", false, ns, false), None);
}

#[test]
fn test_yaml_scan_pass45_flow_keys_nbsp_blank_and_indented_root_block_scalars() {
    // #31a: flow-collection keys (`{a: b}: |`, `[1, {x: "y: z"}]: |`)
    assert_eq!(
        parse_yaml_block_scalar_header("{a: b}: |"),
        Some(ActiveMultiline::YamlBlockScalar {
            parent_indent: 0,
            block_indent: None,
            max_blank_spaces: 0,
        })
    );
    assert_eq!(
        parse_yaml_block_scalar_header("[1, {x: \"y: z\"}]: >2-"),
        Some(ActiveMultiline::YamlBlockScalar {
            parent_indent: 0,
            block_indent: Some(2),
            max_blank_spaces: 0,
        })
    );

    // #31b: U+00A0 is non-blank content and locks block_indent = 2
    let mut mode = ActiveMultiline::YamlBlockScalar {
        parent_indent: 0,
        block_indent: None,
        max_blank_spaces: 0,
    };
    assert!(try_consume_yaml_block_scalar_line(&mut mode, "  \u{00A0}"));
    assert_eq!(
        mode,
        ActiveMultiline::YamlBlockScalar {
            parent_indent: 0,
            block_indent: Some(2),
            max_blank_spaces: 0,
        }
    );

    // #31c: indented root block scalar and `---\n  |`
    let ns = YamlLineCtx::at_node_start_ctx();
    let mut root_state = YamlScanState::new();
    assert_eq!(
        root_state.finish_line("  |", false, ns, false),
        Some(ActiveMultiline::YamlBlockScalar {
            parent_indent: -1,
            block_indent: None,
            max_blank_spaces: 0,
        })
    );
    let mut doc_state = YamlScanState::new();
    assert_eq!(doc_state.finish_line("---", false, ns, false), None);
    assert_eq!(
        doc_state.finish_line("  |", false, ns, false),
        Some(ActiveMultiline::YamlBlockScalar {
            parent_indent: -1,
            block_indent: None,
            max_blank_spaces: 0,
        })
    );
}

#[test]
fn test_yaml_scan_pass46_plain_scalar_continuation_indent_tracking() {
    // #13: block plain scalar continuation sets at_node_start == false when indented deeper,
    // and dedent restores at_node_start == true.
    let mut state = YamlScanState::new();
    let mut ctx = state.begin_line("msg: hello", false);
    assert!(ctx.at_node_start());
    let mut out = String::new();
    let mut pos = 0;
    while pos < "msg: hello".len() {
        pos = state.step_non_quote_byte("msg: hello", pos, &mut ctx, &mut out);
    }
    assert!(ctx.is_in_plain_scalar());
    assert_eq!(state.finish_line(&out, false, ctx, false), None);

    // Indented continuation line starts NOT at node start, so leading `"`/`'` stay plain text.
    let cont_ctx = state.begin_line("  \"world", false);
    assert!(!cont_ctx.at_node_start());
    assert!(cont_ctx.is_in_plain_scalar());

    // Dedented next mapping key exits plain scalar and starts at node start.
    let next_ctx = state.begin_line("next: \"q\"", false);
    assert!(next_ctx.at_node_start());
}
