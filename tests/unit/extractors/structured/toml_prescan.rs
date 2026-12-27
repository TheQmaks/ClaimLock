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

fn build_compound_key80_poc(levels: usize, comma_after_eq: bool) -> String {
    let key80 = format!("a{}", ".a".repeat(79));
    let sep = if comma_after_eq { " = , " } else { " = " };
    let mut out = format!("[{key80}]\n{key80} = ");
    for _ in 0..levels {
        write!(out, "{{{key80}{sep}").unwrap();
    }
    out.push('1');
    for _ in 0..levels {
        out.push('}');
    }
    out.push('\n');
    out
}

#[test]
fn test_prescan_toml_rejects_giant_array_deep_nesting_and_unclosed_string_bypass() {
    // Arrange: ~2 MiB TOML `a=[1,1,...]` (~1M elements)
    let mut giant_array = String::with_capacity(2 * 1024 * 1024 + 16);
    giant_array.push_str("a=[");
    for idx in 0..1_000_000 {
        if idx > 0 {
            giant_array.push(',');
        }
        giant_array.push('1');
    }
    giant_array.push(']');

    // Arrange: deeply nested inline arrays & inline tables
    let deep_depth = MAX_STRUCTURED_DEPTH + 10;
    let deep_arr = format!("a = {}{}", "[".repeat(deep_depth), "]".repeat(deep_depth));
    let deep_tbl = format!("a = {}{}", "{k=".repeat(deep_depth), "}".repeat(deep_depth));

    // Arrange: error-recovery bypass attempt (unclosed single-line basic/literal string before attack)
    let unclosed_basic_attack = format!("bad = \"unclosed\n{deep_arr}\n");
    let unclosed_literal_attack = format!("bad = 'unclosed\n{deep_arr}\n");

    // Act
    let start = Instant::now();
    let giant_err = prescan_toml_bounds(&giant_array, "giant.toml").unwrap_err();
    let deep_arr_err = prescan_toml_bounds(&deep_arr, "deep_arr.toml").unwrap_err();
    let deep_tbl_err = prescan_toml_bounds(&deep_tbl, "deep_tbl.toml").unwrap_err();
    let unclosed_basic_err =
        prescan_toml_bounds(&unclosed_basic_attack, "unclosed_basic.toml").unwrap_err();
    let unclosed_literal_err =
        prescan_toml_bounds(&unclosed_literal_attack, "unclosed_lit.toml").unwrap_err();
    let elapsed = start.elapsed();

    // Assert
    assert_broken_contains(&giant_err, "maximum node count");
    assert_broken_contains(&deep_arr_err, "TOML nesting depth exceeds limit");
    assert_broken_contains(&deep_tbl_err, "TOML nesting depth exceeds limit");
    assert_broken_contains(&unclosed_basic_err, "TOML nesting depth exceeds limit");
    assert_broken_contains(&unclosed_literal_err, "TOML nesting depth exceeds limit");
    assert!(
        elapsed < Duration::from_millis(100),
        "TOML prescan took too long: {elapsed:?}"
    );
}

#[test]
fn test_prescan_toml_allows_tricky_valid_strings_comments_and_multiline_quotes() {
    // Arrange: 200 `[` inside comments, basic, literal, multiline basic/literal, datetimes, multiline inline tables
    let brackets = "[".repeat(200);
    let tricky_toml = format!(
        concat!(
            "# comment with deep brackets {b}\n",
            "basic = \"escaped \\\" {b} \\\\\"\n",
            "literal = 'literal \\ {b}'\n",
            "ml_empty = \"\"\"\"\"\"\n",
            "ml_one_quote = \"\"\"{b}\"\"\"\"\n",
            "ml_two_quotes = \"\"\"{b}\"\"\"\"\"\n",
            "ml_escaped = \"\"\"hello \\\"\\\"\\\" {b} \\\\\"\"\"\n",
            "ml_lit_empty = ''''''\n",
            "ml_lit_one = '''{b}''''\n",
            "ml_lit_two = '''{b}'''''\n",
            "after = {{\n  ok = true,\n  dt = 1979-05-27 07:32:00.123,\n  k.sub = 1.5,\n  list = [1, 2, 3],\n}}\n",
        ),
        b = brackets,
    );

    // Act & Assert
    prescan_toml_bounds(&tricky_toml, "tricky.toml").unwrap();
    let (parsed, _) = parse_structured_to_json(&tricky_toml, "tricky.toml", "tricky.toml").unwrap();
    assert_eq!(parsed["ml_empty"], "");
    assert_eq!(parsed["ml_one_quote"], format!("{brackets}\""));
    assert_eq!(parsed["ml_two_quotes"], format!("{brackets}\"\""));
    assert_eq!(parsed["ml_lit_empty"], "");
    assert_eq!(parsed["ml_lit_one"], format!("{brackets}'"));
    assert_eq!(parsed["ml_lit_two"], format!("{brackets}''"));
    assert_eq!(parsed["after"]["ok"], true);
    assert_eq!(parsed["after"]["k"]["sub"], 1.5);
    assert_eq!(
        parsed["after"]["dt"]["$toml_datetime"],
        "1979-05-27T07:32:00.123"
    );
}

#[test]
fn test_prescan_toml_rejects_dotted_key_inline_table_array_and_header_bombs() {
    // Arrange: dotted-key, inline-table, empty-array, and table-header bombs
    let mut dotted_bomb = String::with_capacity(2_000 * 160);
    let suffix = ".a".repeat(75);
    for idx in 0..2_000 {
        writeln!(dotted_bomb, "k{idx}{suffix}=1").unwrap();
    }

    let mut inline_bomb = String::with_capacity(100_005 * 6 + 16);
    inline_bomb.push_str("a=[");
    for idx in 0..100_005 {
        if idx > 0 {
            inline_bomb.push(',');
        }
        inline_bomb.push_str("{k=1}");
    }
    inline_bomb.push(']');

    let mut empty_arr_bomb = String::with_capacity(100_005 * 3 + 16);
    empty_arr_bomb.push_str("a=[");
    for idx in 0..100_005 {
        if idx > 0 {
            empty_arr_bomb.push(',');
        }
        empty_arr_bomb.push_str("[]");
    }
    empty_arr_bomb.push(']');

    let mut header_bomb = String::with_capacity(100_005 * 9);
    for idx in 0..100_005 {
        writeln!(header_bomb, "[t{idx}]").unwrap();
    }
    let desync_header_bomb = format!("bad = [\n{header_bomb}");

    // Act & Assert
    let start = Instant::now();
    for (name, src) in [
        ("dotted.toml", dotted_bomb.as_str()),
        ("inline.toml", inline_bomb.as_str()),
        ("empty_arr.toml", empty_arr_bomb.as_str()),
        ("headers.toml", header_bomb.as_str()),
        ("desync.toml", desync_header_bomb.as_str()),
    ] {
        assert_broken_contains(
            &prescan_toml_bounds(src, name).unwrap_err(),
            "maximum node count",
        );
    }
    assert!(
        start.elapsed() < Duration::from_millis(250),
        "TOML prescan bomb checks took too long"
    );
}

#[test]
fn test_prescan_toml_profile_limits_allow_valid_floats_and_lockfiles() {
    // Arrange: valid 100k floats array + shallow wide CONFIG/LOCKFILE dotted bomb + 1k lock bindings
    let mut valid_floats = String::with_capacity(100_000 * 4 + 16);
    valid_floats.push_str("f=[");
    for idx in 0..100_000 {
        if idx > 0 {
            valid_floats.push(',');
        }
        valid_floats.push_str("1.5");
    }
    valid_floats.push(']');

    let mut meta_dotted_over = String::new();
    for idx in 0..120 {
        writeln!(meta_dotted_over, "k{idx}{}=1", ".a".repeat(10)).unwrap();
    }
    let meta_depth_over = format!("a = {}{}", "[".repeat(17), "]".repeat(17));
    let mut lock_1k_bindings = String::from("version = 1\n");
    for idx in 0..1_000 {
        writeln!(
            lock_1k_bindings,
            "[[bindings]]\nsource = \"d{idx}.md\"\ntarget = \"s.rs\"\nslice = \"exists\"\nsig = \"sha256:0\""
        )
        .unwrap();
    }

    // Act & Assert
    prescan_toml_bounds_with_limits(&valid_floats, TomlPrescanLimits::STRUCTURED).unwrap();
    assert_eq!(
        prescan_toml_bounds_with_limits(&meta_dotted_over, TomlPrescanLimits::CONFIG),
        Err(TomlPrescanViolation::Complexity)
    );
    assert_eq!(
        prescan_toml_bounds_with_limits(&meta_depth_over, TomlPrescanLimits::CONFIG),
        Err(TomlPrescanViolation::Depth(16))
    );
    assert_eq!(
        prescan_toml_bounds_with_limits(&meta_dotted_over, TomlPrescanLimits::LOCKFILE),
        Err(TomlPrescanViolation::Complexity)
    );
    prescan_toml_bounds_with_limits(&lock_1k_bindings, TomlPrescanLimits::LOCKFILE).unwrap();
}

#[test]
fn test_prescan_toml_rejects_compound_dotted_inline_table_and_header_depth_bypasses() {
    // Arrange: 6,480-deep DeTable compound PoC + headerless, alternating, unclosed-string, meta
    let key80 = format!("a{}", ".a".repeat(79));
    let compound_poc = build_compound_key80_poc(79, false);
    let headerless = format!("{key80} = {{{key80} = 1}}\n");
    let key40 = format!("a{}", ".a".repeat(39));
    let alternating = format!("{key40} = [{{{key40} = [{{{key40} = [{{{key40} = 1}}]}}]}}]\n");
    let unclosed_inline = format!("bad = [\n{{{key80} = {{{key80} = 1}}}}\n");
    let unclosed_header = format!("bad = \"unclosed\n[a{}]\n", ".a".repeat(200));

    let key58 = format!("a{}", ".a".repeat(57));
    let mut meta_compound = format!("{key58} = ");
    for _ in 0..15 {
        write!(meta_compound, "{{{key58} = ").unwrap();
    }
    meta_compound.push('1');
    for _ in 0..15 {
        meta_compound.push('}');
    }

    // Act & Assert
    let start = Instant::now();
    for (name, src) in [
        ("poc.toml", compound_poc.as_str()),
        ("headerless.toml", headerless.as_str()),
        ("alt.toml", alternating.as_str()),
        ("unclosed_in.toml", unclosed_inline.as_str()),
        ("unclosed_hdr.toml", unclosed_header.as_str()),
    ] {
        assert_broken_contains(
            &prescan_toml_bounds(src, name).unwrap_err(),
            "TOML nesting depth exceeds limit",
        );
    }
    assert_broken_contains(
        &parse_structured_to_json(&compound_poc, "poc.toml", "poc.toml").unwrap_err(),
        "TOML nesting depth exceeds limit",
    );
    assert_eq!(
        prescan_toml_bounds_with_limits(&meta_compound, TomlPrescanLimits::CONFIG),
        Err(TomlPrescanViolation::Depth(16))
    );
    assert_eq!(
        prescan_toml_bounds_with_limits(&meta_compound, TomlPrescanLimits::LOCKFILE),
        Err(TomlPrescanViolation::Depth(16))
    );
    assert!(
        start.elapsed() < Duration::from_millis(100),
        "compound TOML depth checks took too long"
    );
}

#[test]
fn test_prescan_toml_allows_valid_multiline_sibling_quoted_and_exact_depth_toml() {
    // Arrange
    let multiline_arr = "arr = [\n  [1, 2],\n  [3, 4],\n]\n";
    let sibling_inline_dotted = "a = { k1.a = 1.5, k2.b = 2.5, k3.c = 3.5 }\n";
    let quoted_dotted = "\"a.b.c\".d = 1\n";
    let sibling_headers = "[a.b.c]\nx = 1\n[d]\ny = 2\n";
    let exact_depth_arr = format!(
        "a = {}{}\n",
        "[".repeat(MAX_STRUCTURED_DEPTH),
        "]".repeat(MAX_STRUCTURED_DEPTH)
    );

    // Act & Assert
    for (name, src) in [
        ("ml_arr.toml", multiline_arr),
        ("sibling_inline.toml", sibling_inline_dotted),
        ("quoted.toml", quoted_dotted),
        ("headers.toml", sibling_headers),
    ] {
        prescan_toml_bounds(src, name).unwrap();
        parse_structured_to_json(src, name, name).unwrap();
    }
    prescan_toml_bounds(&exact_depth_arr, "exact_arr.toml").unwrap();
}

#[test]
fn test_prescan_toml_rejects_atom_quote_bare_cr_and_leading_bom_bypasses() {
    // Arrange: lexer-parity bypasses (atom-embedded quotes, bare CR, leading UTF-8 BOM)
    let deep_body = build_compound_key80_poc(79, false);
    let atom_ml_basic = format!("x = a\"\"\"\n{deep_body}");
    let atom_ml_literal = format!("x = a'''\n{deep_body}");
    let atom_basic = format!("x = a\"\n{deep_body}");
    let atom_literal = format!("x = a'\n{deep_body}");
    let cr_comment_depth = format!("#\r{}", deep_body.replace('\n', "\r"));
    let mut cr_headers = String::from("#\r");
    for idx in 0..1_200 {
        write!(cr_headers, "[t{idx}]\r").unwrap();
    }
    let bom_depth_over = format!("\u{FEFF}[a{}]\nb.c = 1\n", ".a".repeat(15));
    let mut bom_headers_over = String::from("\u{FEFF}");
    for idx in 0..1_030 {
        writeln!(bom_headers_over, "[t{idx}]").unwrap();
    }
    let bom_valid = "\u{FEFF}[server]\nport = 8080\n";

    // Act & Assert
    for (name, src) in [
        ("atom_mlb.toml", atom_ml_basic.as_str()),
        ("atom_mll.toml", atom_ml_literal.as_str()),
        ("atom_b.toml", atom_basic.as_str()),
        ("atom_l.toml", atom_literal.as_str()),
        ("cr_depth.toml", cr_comment_depth.as_str()),
    ] {
        assert_broken_contains(
            &prescan_toml_bounds(src, name).unwrap_err(),
            "TOML nesting depth exceeds limit",
        );
        assert_broken_contains(
            &parse_structured_to_json(src, name, name).unwrap_err(),
            "TOML nesting depth exceeds limit",
        );
    }
    assert_eq!(
        prescan_toml_bounds_with_limits(&cr_comment_depth, TomlPrescanLimits::CONFIG),
        Err(TomlPrescanViolation::Depth(16))
    );
    assert_eq!(
        prescan_toml_bounds_with_limits(&cr_headers, TomlPrescanLimits::CONFIG),
        Err(TomlPrescanViolation::Complexity)
    );
    assert_eq!(
        prescan_toml_bounds_with_limits(&bom_depth_over, TomlPrescanLimits::CONFIG),
        Err(TomlPrescanViolation::Depth(16))
    );
    assert_eq!(
        prescan_toml_bounds_with_limits(&bom_depth_over, TomlPrescanLimits::LOCKFILE),
        Err(TomlPrescanViolation::Depth(16))
    );
    assert_eq!(
        prescan_toml_bounds_with_limits(&bom_headers_over, TomlPrescanLimits::CONFIG),
        Err(TomlPrescanViolation::Complexity)
    );

    prescan_toml_bounds(bom_valid, "bom.toml").unwrap();
    let (parsed, _) = parse_structured_to_json(bom_valid, "bom.toml", "bom.toml").unwrap();
    assert_eq!(parsed["server"]["port"], 8080);
}

#[test]
fn test_prescan_toml_rejects_inline_comma_phantom_frame_recursion_guard_and_aot_desyncs() {
    // Arrange: Pass 11 parser-state-machine desync PoCs
    let key80 = format!("a{}", ".a".repeat(79));
    let combined_poc = format!("{{\n{}", build_compound_key80_poc(74, true));
    let comma_in_needs_value = format!("r = {{{key80} = , {{{key80} = 1}}}}\n");
    let comma_in_needs_equals = format!("r = {{{key80} , {{{key80} = 1}}}}\n");
    let missing_equals_inline = format!("r = {{{key80} {{{key80} = 1}}}}\n");
    let phantom_top_brace = format!("{{\n[{key80}]\n}}\n{key80} = 1\n");
    let phantom_after_val = format!("a = 1 {{\n[{key80}]\n}}\n{key80} = 1\n");
    let phantom_after_hdr = format!("[x] {{\n[{key80}]\n}}\n{key80} = 1\n");
    let phantom_after_key = format!("a {{\n[{key80}]\n}}\n{key80} = 1\n");
    let rec_guard_desync = format!(
        "a = {}{{{}\n[{key80}]\n{key80} = 1\n",
        "[".repeat(81),
        "]".repeat(81)
    );

    let mut nested_aot = String::new();
    for segs in 1..=65 {
        let path = format!("a{}", ".a".repeat(segs - 1));
        writeln!(nested_aot, "[[{path}]]").unwrap();
    }

    let key10 = format!("a{}", ".a".repeat(9));
    let meta_comma_bypass = format!("r = {{{key10} = , {{{key10} = 1}}}}\n");

    // Act & Assert on a constrained 512 KiB stack so any bypass would immediately overflow
    let combined_clone = combined_poc.clone();
    std::thread::Builder::new()
        .stack_size(512 * 1024)
        .spawn(move || {
            let err = parse_structured_to_json(&combined_clone, "combined.toml", "combined.toml")
                .unwrap_err();
            assert_broken_contains(&err, "TOML nesting depth exceeds limit");
        })
        .unwrap()
        .join()
        .unwrap();

    for (name, src) in [
        ("combined.toml", combined_poc.as_str()),
        ("comma_val.toml", comma_in_needs_value.as_str()),
        ("comma_eq.toml", comma_in_needs_equals.as_str()),
        ("no_eq.toml", missing_equals_inline.as_str()),
        ("phantom_top.toml", phantom_top_brace.as_str()),
        ("phantom_val.toml", phantom_after_val.as_str()),
        ("phantom_hdr.toml", phantom_after_hdr.as_str()),
        ("phantom_key.toml", phantom_after_key.as_str()),
        ("rec_guard.toml", rec_guard_desync.as_str()),
        ("nested_aot.toml", nested_aot.as_str()),
    ] {
        assert_broken_contains(
            &prescan_toml_bounds(src, name).unwrap_err(),
            "TOML nesting depth exceeds limit",
        );
    }
    assert_eq!(
        prescan_toml_bounds_with_limits(&meta_comma_bypass, TomlPrescanLimits::CONFIG),
        Err(TomlPrescanViolation::Depth(16))
    );
    assert_eq!(
        prescan_toml_bounds_with_limits(&meta_comma_bypass, TomlPrescanLimits::LOCKFILE),
        Err(TomlPrescanViolation::Depth(16))
    );
}

#[test]
fn test_prescan_toml_rejects_memory_amplification_recovery_and_raw_token_bombs() {
    // Arrange: Pass 12 memory-amplification triggers (uncharged recovery containers & raw tokens)
    let synth_inline_cfg = format!("a = [{}]", "}".repeat(1_050));
    let synth_inline_struct = format!("a = [{}]", "}".repeat(100_050));
    let unsep_arr_cfg = format!("a = [{}]", "\"\"''".repeat(16_500));
    let unsep_arr_struct = format!("a = [{}]", "\"\"''".repeat(150_050));
    let unsep_tbl_cfg = format!("a = {{{}}}", "\"\" ".repeat(33_000));
    let unsep_tbl_struct = format!("a = {{{}}}", "\"\" ".repeat(300_050));
    let raw_brackets_cfg = "]".repeat(200_050);
    let raw_newlines_struct = "\n".repeat(900_050);

    // Act & Assert
    let start = Instant::now();
    for (src, limits) in [
        (synth_inline_cfg.as_str(), TomlPrescanLimits::CONFIG),
        (synth_inline_cfg.as_str(), TomlPrescanLimits::LOCKFILE),
        (synth_inline_struct.as_str(), TomlPrescanLimits::STRUCTURED),
        (unsep_arr_cfg.as_str(), TomlPrescanLimits::CONFIG),
        (unsep_arr_struct.as_str(), TomlPrescanLimits::STRUCTURED),
        (unsep_tbl_cfg.as_str(), TomlPrescanLimits::CONFIG),
        (unsep_tbl_struct.as_str(), TomlPrescanLimits::STRUCTURED),
        (raw_brackets_cfg.as_str(), TomlPrescanLimits::CONFIG),
        (raw_newlines_struct.as_str(), TomlPrescanLimits::STRUCTURED),
    ] {
        assert_eq!(
            prescan_toml_bounds_with_limits(src, limits),
            Err(TomlPrescanViolation::Complexity)
        );
    }
    assert!(
        start.elapsed() < Duration::from_millis(250),
        "TOML amplification checks took too long"
    );
}

#[test]
fn test_prescan_toml_blocks_unclosed_aot_carryover_and_allows_unrelated_aots() {
    // Arrange: Pass 12 unclosed-`[[` AoT carry-over (2x depth bypass) + escaped-key AoT alias
    let mut unclosed_aot_struct = String::new();
    let mut single_bracket_aot = String::new();
    for segs in 1..=65 {
        let path = format!("k{}", ".k".repeat(segs - 1));
        writeln!(unclosed_aot_struct, "[[x\n[{path}]").unwrap();
        writeln!(single_bracket_aot, "[[x]\n[{path}]").unwrap();
    }
    let mut unclosed_aot_meta = String::new();
    for segs in 1..=9 {
        let path = format!("k{}", ".k".repeat(segs - 1));
        writeln!(unclosed_aot_meta, "[[x\n[{path}]").unwrap();
    }
    let mut aliased_aot = String::new();
    for segs in 1..=65 {
        let mut path = String::from("\"\\u0061\"");
        for idx in 1..segs {
            path.push('.');
            path.push_str(if idx % 2 == 0 { "'a'" } else { "\"\\x61\"" });
        }
        writeln!(aliased_aot, "[[{path}]]").unwrap();
    }

    // Arrange: valid TOML with independent AoTs + unrelated deeper standard table (no false reject)
    let mut valid_meta_unrelated = String::new();
    for len in 1..=8 {
        let path = format!("a{len}{}", ".s".repeat(len - 1));
        writeln!(valid_meta_unrelated, "[[{path}]]\nv = {len}").unwrap();
    }
    writeln!(valid_meta_unrelated, "[u{}]\nok = true", ".u".repeat(8)).unwrap();

    let mut valid_struct_unrelated = String::new();
    for len in 1..=64 {
        let path = format!("a{len}{}", ".s".repeat(len - 1));
        writeln!(valid_struct_unrelated, "[[{path}]]\nv = {len}").unwrap();
    }
    writeln!(valid_struct_unrelated, "[u{}]\nok = true", ".u".repeat(64)).unwrap();

    // Act & Assert: bypasses rejected
    for (name, src) in [
        ("unclosed_aot.toml", unclosed_aot_struct.as_str()),
        ("single_br_aot.toml", single_bracket_aot.as_str()),
        ("aliased_aot.toml", aliased_aot.as_str()),
    ] {
        assert_broken_contains(
            &prescan_toml_bounds(src, name).unwrap_err(),
            "TOML nesting depth exceeds limit",
        );
    }
    assert_eq!(
        prescan_toml_bounds_with_limits(&unclosed_aot_meta, TomlPrescanLimits::CONFIG),
        Err(TomlPrescanViolation::Depth(16))
    );
    assert_eq!(
        prescan_toml_bounds_with_limits(&unclosed_aot_meta, TomlPrescanLimits::LOCKFILE),
        Err(TomlPrescanViolation::Depth(16))
    );

    // Act & Assert: valid unrelated AoTs accepted and parse cleanly
    prescan_toml_bounds_with_limits(&valid_meta_unrelated, TomlPrescanLimits::CONFIG).unwrap();
    prescan_toml_bounds_with_limits(&valid_meta_unrelated, TomlPrescanLimits::LOCKFILE).unwrap();
    prescan_toml_bounds(&valid_struct_unrelated, "unrelated.toml").unwrap();
    parse_structured_to_json(&valid_meta_unrelated, "meta_ok.toml", "meta_ok.toml").unwrap();
    parse_structured_to_json(&valid_struct_unrelated, "struct_ok.toml", "struct_ok.toml").unwrap();
}
