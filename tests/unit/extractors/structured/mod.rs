use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use tempfile::TempDir;

use super::*;
use crate::extractors::tests::read_utf8_normalized;
use crate::extractors::{
    MAX_SNAPSHOT_BYTES, MAX_SNAPSHOT_LINES, TargetKind, classify_target, format_target_label,
};
use crate::models::IssueKind;

pub(super) struct StructuredConfigExtractor;

impl StructuredConfigExtractor {
    pub(super) fn extract(
        file_path: &Path,
        rel_path: &str,
        selector: Option<&str>,
        slice_kind: SliceKind,
    ) -> Result<EvidenceResult, ClaimLockError> {
        let target_label = format_target_label(rel_path, selector);
        validate_structured_slice(slice_kind, &target_label)?;
        let content = read_utf8_normalized(file_path, &target_label)?;
        match classify_target(rel_path) {
            TargetKind::DotEnv => {
                let (entries, _) = parse_dotenv_bounded(&content, &target_label)?;
                extract_from_env(&entries, &target_label, selector, slice_kind)
            }
            TargetKind::Structured { is_xml } => {
                let parsed = parse_structured_document(&content, rel_path, &target_label)?;
                StructuredCachedFile::with_typed_yaml_keys(parsed.root, parsed.has_typed_yaml_keys)
                    .extract(&target_label, selector, slice_kind, is_xml)
            }
            _ => {
                let parsed = parse_structured_document(&content, rel_path, &target_label)?;
                StructuredCachedFile::with_typed_yaml_keys(parsed.root, parsed.has_typed_yaml_keys)
                    .extract(&target_label, selector, slice_kind, false)
            }
        }
    }
}

#[test]
fn test_yaml_value_and_body_are_key_order_and_comment_invariant() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let f1 = dir.path().join("a.yaml");
    let f2 = dir.path().join("b.yaml");
    fs::write(&f1, "# comment\nqueue:\n  backend: sqs\n  retries: 3\n").unwrap();
    fs::write(&f2, "queue:\r\n  retries: 3\r\n  backend: sqs\r\n").unwrap();

    // Act
    let r1 =
        StructuredConfigExtractor::extract(&f1, "a.yaml", Some("queue"), SliceKind::Value).unwrap();
    let r2 =
        StructuredConfigExtractor::extract(&f2, "b.yaml", Some("queue"), SliceKind::Value).unwrap();
    let backend =
        StructuredConfigExtractor::extract(&f1, "a.yaml", Some("queue.backend"), SliceKind::Value)
            .unwrap();

    // Assert
    assert_eq!(r1.sig, r2.sig);
    assert_eq!(backend.canonical, "\"sqs\"");
}

#[test]
fn test_json_toml_and_env_slices_and_error_contracts() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let json_f = dir.path().join("pkg.json");
    let toml_f = dir.path().join("Cargo.toml");
    let env_f = dir.path().join(".env.example");
    fs::write(
        &json_f,
        r#"{"scripts":{"build":"vite"},"arr":[{"name":"x"}]}"#,
    )
    .unwrap();
    fs::write(&toml_f, "[package]\nname = \"demo\"\n").unwrap();
    fs::write(
        &env_f,
        "# header\nexport SQS_QUEUE_URL=\"https://sqs.local/q\"\nPORT=8080\n",
    )
    .unwrap();

    // Act
    let json_val = StructuredConfigExtractor::extract(
        &json_f,
        "pkg.json",
        Some("arr[0].name"),
        SliceKind::Value,
    )
    .unwrap();
    let toml_val = StructuredConfigExtractor::extract(
        &toml_f,
        "Cargo.toml",
        Some("package.name"),
        SliceKind::Value,
    )
    .unwrap();
    let env_val = StructuredConfigExtractor::extract(
        &env_f,
        ".env.example",
        Some("SQS_QUEUE_URL"),
        SliceKind::Value,
    )
    .unwrap();
    let env_body =
        StructuredConfigExtractor::extract(&env_f, ".env.example", None, SliceKind::Body).unwrap();
    let env_exists =
        StructuredConfigExtractor::extract(&env_f, ".env.example", Some("PORT"), SliceKind::Exists)
            .unwrap();
    let unsupported = StructuredConfigExtractor::extract(
        &json_f,
        "pkg.json",
        Some("scripts"),
        SliceKind::Signature,
    )
    .unwrap_err();
    let missing = StructuredConfigExtractor::extract(
        &toml_f,
        "Cargo.toml",
        Some("package.missing"),
        SliceKind::Value,
    )
    .unwrap_err();

    // Assert
    assert_eq!(json_val.canonical, "\"x\"");
    assert_eq!(toml_val.canonical, "\"demo\"");
    assert_eq!(env_val.canonical, "\"https://sqs.local/q\"");
    assert_eq!(
        env_body.canonical,
        "PORT=\"8080\"\nSQS_QUEUE_URL=\"https://sqs.local/q\""
    );
    assert_eq!(env_exists.canonical, "exists");
    assert_eq!(env_exists.snapshot, None);
    assert!(matches!(
        unsupported,
        ClaimLockError::TargetResolution {
            kind: IssueKind::UnsupportedSlice,
            ..
        }
    ));
    assert!(matches!(
        missing,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ..
        }
    ));
}

#[test]
fn test_yaml_merge_keys_tags_typed_keys_floats_and_toml_datetimes() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let merge_yaml = dir.path().join("merge.yaml");
    let tag_a = dir.path().join("tag_a.yaml");
    let tag_b = dir.path().join("tag_b.yaml");
    let typed_yaml = dir.path().join("typed.yaml");
    let float_yaml = dir.path().join("float.yaml");
    let toml_dt = dir.path().join("dt.toml");
    let toml_str = dir.path().join("str.toml");

    fs::write(
        &merge_yaml,
        "defaults: &def\n  retries: 3\n  backend: sqs\nservice:\n  <<: *def\n  retries: 5\n",
    )
    .unwrap();
    fs::write(&tag_a, "bucket: !Ref OrdersBucket\n").unwrap();
    fs::write(&tag_b, "bucket: !Sub OrdersBucket\n").unwrap();
    fs::write(
        &typed_yaml,
        "map:\n  \"1\": str_one\n  1: int_one\n  8080: http\n",
    )
    .unwrap();
    fs::write(&float_yaml, "a: .inf\nb: \".inf\"\n").unwrap();
    fs::write(&toml_dt, "released = 2026-01-01\n").unwrap();
    fs::write(&toml_str, "released = \"2026-01-01\"\n").unwrap();

    // Act
    let get = |path: &Path, rel: &str, sel: &str| {
        StructuredConfigExtractor::extract(path, rel, Some(sel), SliceKind::Value).unwrap()
    };
    let merged_backend = get(&merge_yaml, "merge.yaml", "service.backend");
    let merged_retries = get(&merge_yaml, "merge.yaml", "service.retries");
    let ta = get(&tag_a, "tag_a.yaml", "bucket");
    let tb = get(&tag_b, "tag_b.yaml", "bucket");
    let typed_map = get(&typed_yaml, "typed.yaml", "map");
    let port_8080 = get(&typed_yaml, "typed.yaml", "map.8080");
    let fl_a = get(&float_yaml, "float.yaml", "a");
    let fl_b = get(&float_yaml, "float.yaml", "b");
    let dt_val = get(&toml_dt, "dt.toml", "released");
    let str_val = get(&toml_str, "str.toml", "released");

    // Assert
    assert_eq!(merged_backend.canonical, "\"sqs\"");
    assert_eq!(merged_retries.canonical, "5");
    assert_ne!(ta.sig, tb.sig);
    assert!(typed_map.canonical.contains("str_one"));
    assert!(typed_map.canonical.contains("int_one"));
    assert_eq!(port_8080.canonical, "\"http\"");
    assert_ne!(fl_a.sig, fl_b.sig);
    assert_ne!(dt_val.sig, str_val.sig);
}

#[test]
fn test_yaml_rejects_alias_bombs() {
    // Arrange
    let dir = TempDir::new().unwrap();

    // YAML alias bomb: 64KB string referenced 400 times (~26MB > 16MB budget)
    let big_str = "A".repeat(64 * 1024);
    let mut bomb_bytes = format!("base: &b \"{big_str}\"\nlist:\n");
    for _ in 0..400 {
        bomb_bytes.push_str("  - *b\n");
    }
    let bomb_bytes_file = dir.path().join("bomb_bytes.yaml");
    fs::write(&bomb_bytes_file, bomb_bytes).unwrap();

    // YAML billion-laughs node bomb (4^10 = 1,048,576 nodes > 100,000 budget)
    let bomb_nodes_file = dir.path().join("bomb_nodes.yaml");
    fs::write(
        &bomb_nodes_file,
        concat!(
            "a: &a [1, 1, 1, 1]\n",
            "b: &b [*a, *a, *a, *a]\n",
            "c: &c [*b, *b, *b, *b]\n",
            "d: &d [*c, *c, *c, *c]\n",
            "e: &e [*d, *d, *d, *d]\n",
            "f: &f [*e, *e, *e, *e]\n",
            "g: &g [*f, *f, *f, *f]\n",
            "h: &h [*g, *g, *g, *g]\n",
            "i: &i [*h, *h, *h, *h]\n",
            "j: [*i, *i, *i, *i]\n",
        ),
    )
    .unwrap();

    // Act
    let byte_bomb_err = StructuredConfigExtractor::extract(
        &bomb_bytes_file,
        "bomb_bytes.yaml",
        None,
        SliceKind::Body,
    )
    .unwrap_err();
    let node_bomb_err = StructuredConfigExtractor::extract(
        &bomb_nodes_file,
        "bomb_nodes.yaml",
        None,
        SliceKind::Body,
    )
    .unwrap_err();

    // Assert
    assert!(matches!(
        byte_bomb_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ..
        }
    ));
    assert!(matches!(
        node_bomb_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ..
        }
    ));
}

#[test]
fn test_json_bounded_streaming_rejects_oversized_arrays_deep_nesting_and_trailing_tokens() {
    // Arrange
    let mut oversized_array = String::from("[");
    for idx in 0..=MAX_STRUCTURED_NODES {
        if idx > 0 {
            oversized_array.push(',');
        }
        oversized_array.push('0');
    }
    oversized_array.push(']');

    let depth = MAX_STRUCTURED_DEPTH + 4;
    let deeply_nested = format!("{}{}", "[".repeat(depth), "]".repeat(depth));
    let trailing_tokens = r#"{"a": 1} {"b": 2}"#;

    // Act
    let oversized_err =
        parse_structured_to_json(&oversized_array, "big.json", "big.json").unwrap_err();
    let deep_err = parse_structured_to_json(&deeply_nested, "deep.json", "deep.json").unwrap_err();
    let trailing_err =
        parse_structured_to_json(trailing_tokens, "trailing.json", "trailing.json").unwrap_err();

    // Assert
    assert!(matches!(
        oversized_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ref detail,
            ..
        } if detail.contains("maximum node count")
    ));
    assert!(matches!(
        deep_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ..
        }
    ));
    assert!(matches!(
        trailing_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ..
        }
    ));
}

#[test]
fn test_toml_bounded_streaming_rejects_oversized_collections_and_deep_nesting() {
    // Arrange: oversized array (> MAX_STRUCTURED_NODES)
    let mut oversized_array = String::from("items = [");
    for idx in 0..=MAX_STRUCTURED_NODES {
        if idx > 0 {
            oversized_array.push(',');
        }
        oversized_array.push('1');
    }
    oversized_array.push(']');

    // Arrange: oversized table (> MAX_STRUCTURED_NODES)
    let mut oversized_table = String::new();
    for idx in 0..=MAX_STRUCTURED_NODES {
        use std::fmt::Write as _;
        writeln!(oversized_table, "k{idx} = 1").unwrap();
    }

    // Arrange: deeply nested inline arrays, single dotted-key, and split header+key (> MAX_STRUCTURED_DEPTH)
    let depth = MAX_STRUCTURED_DEPTH + 4;
    let deep_inline = format!("a = {}{}", "[".repeat(depth), "]".repeat(depth));
    let deep_dotted = format!("{} = 1\n", vec!["a"; depth].join("."));
    let split_half = (MAX_STRUCTURED_DEPTH / 2) + 4;
    let deep_split = format!(
        "[{}]\n{} = 1\n",
        vec!["a"; split_half].join("."),
        vec!["b"; split_half].join(".")
    );

    // Act
    let array_err = parse_structured_to_json(&oversized_array, "arr.toml", "arr.toml").unwrap_err();
    let table_err = parse_structured_to_json(&oversized_table, "tbl.toml", "tbl.toml").unwrap_err();
    let inline_err =
        parse_structured_to_json(&deep_inline, "inline.toml", "inline.toml").unwrap_err();
    let dotted_err =
        parse_structured_to_json(&deep_dotted, "dotted.toml", "dotted.toml").unwrap_err();
    let split_err = parse_structured_to_json(&deep_split, "split.toml", "split.toml").unwrap_err();

    // Assert
    assert!(matches!(
        array_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ref detail,
            ..
        } if detail.contains("maximum node count")
    ));
    assert!(matches!(
        table_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ref detail,
            ..
        } if detail.contains("maximum node count")
    ));
    assert!(matches!(
        inline_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ..
        }
    ));
    assert!(matches!(
        dotted_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ..
        }
    ));
    assert!(matches!(
        split_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ref detail,
            ..
        } if detail.contains("nesting depth exceeds limit")
    ));
}

#[test]
fn test_toml_and_json_canonical_parity_datetimes_scalars_and_key_sorting() {
    // Arrange
    let toml_a = concat!(
        "z_bool = false\n",
        "m_int = -42\n",
        "a_float = 3.5\n",
        "b_inf = inf\n",
        "c_ninf = -inf\n",
        "d_nan = nan\n",
        "e_odt = 1979-05-27T07:32:00Z\n",
        "f_ldt = 1979-05-27T07:32:00\n",
        "g_ld = 2026-01-01\n",
        "h_lt = 07:32:00\n",
        "i_dates = [2026-01-01, 2026-01-02]\n",
        "[nested]\n",
        "second = true\n",
        "first = \"ok\"\n",
    );
    let toml_b = concat!(
        "[nested]\n",
        "first = \"ok\"\n",
        "second = true\n",
        "[root]\n",
        "unused = 0\n",
    );
    let toml_reordered = concat!(
        "a_float = 3.5\n",
        "b_inf = inf\n",
        "c_ninf = -inf\n",
        "d_nan = nan\n",
        "e_odt = 1979-05-27T07:32:00Z\n",
        "f_ldt = 1979-05-27T07:32:00\n",
        "g_ld = 2026-01-01\n",
        "h_lt = 07:32:00\n",
        "i_dates = [2026-01-01, 2026-01-02]\n",
        "m_int = -42\n",
        "z_bool = false\n",
        "[nested]\n",
        "first = \"ok\"\n",
        "second = true\n",
    );
    let json_literal_sentinel = r#"{"z":1,"a":{"$__toml_private_datetime":"2026-01-01"}}"#;

    // Act
    let (parsed_a, bytes_a) = parse_structured_to_json(toml_a, "a.toml", "a.toml").unwrap();
    let (parsed_reordered, _) =
        parse_structured_to_json(toml_reordered, "r.toml", "r.toml").unwrap();
    let (parsed_b, _) = parse_structured_to_json(toml_b, "b.toml", "b.toml").unwrap();
    let (parsed_json, bytes_json) =
        parse_structured_to_json(json_literal_sentinel, "s.json", "s.json").unwrap();
    assert!(bytes_a > 0);
    assert!(bytes_json > 0);

    let canonical_a = serde_json::to_string(&parsed_a).unwrap();
    let canonical_reordered = serde_json::to_string(&parsed_reordered).unwrap();
    let nested_ev = extract_from_json(
        &parsed_b,
        "b.toml#nested",
        Some("nested"),
        SliceKind::Value,
        false,
    )
    .unwrap();
    let json_canonical = serde_json::to_string(&parsed_json).unwrap();

    // Assert
    assert_eq!(canonical_a, canonical_reordered);
    assert_eq!(
        canonical_a,
        concat!(
            r#"{"a_float":3.5,"b_inf":{"$float":"inf"},"c_ninf":{"$float":"-inf"},"#,
            r#""d_nan":{"$float":"nan"},"e_odt":{"$toml_datetime":"1979-05-27T07:32:00Z"},"#,
            r#""f_ldt":{"$toml_datetime":"1979-05-27T07:32:00"},"#,
            r#""g_ld":{"$toml_datetime":"2026-01-01"},"h_lt":{"$toml_datetime":"07:32:00"},"#,
            r#""i_dates":[{"$toml_datetime":"2026-01-01"},{"$toml_datetime":"2026-01-02"}],"#,
            r#""m_int":-42,"nested":{"first":"ok","second":true},"z_bool":false}"#
        )
    );
    assert_eq!(nested_ev.canonical, r#"{"first":"ok","second":true}"#);
    // JSON must NOT rewrite a literal `$__toml_private_datetime` key.
    assert_eq!(
        json_canonical,
        r#"{"a":{"$__toml_private_datetime":"2026-01-01"},"z":1}"#
    );
}

#[test]
fn test_structured_budget_enforces_byte_limit_for_json_and_direct_calls() {
    // Arrange
    let oversized_json = format!("[\"{}\"]", "a".repeat(MAX_STRUCTURED_BYTES + 1));
    let mut budget = StructuredBudget::new("JSON");

    // Act
    let json_err = parse_structured_to_json(&oversized_json, "huge.json", "huge.json").unwrap_err();
    let direct_err = budget
        .charge_target(MAX_STRUCTURED_BYTES, 0, "direct.json")
        .unwrap_err();

    // Assert
    assert!(matches!(
        json_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ref detail,
            ..
        } if detail.contains("expanded size exceeds maximum budget")
    ));
    assert!(matches!(
        direct_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ref detail,
            ..
        } if detail.contains("expanded size exceeds maximum budget")
    ));
}

#[test]
fn test_toml_single_line_errors_stay_short_without_raw_source_or_carets() {
    // Arrange: 256 KiB single-line syntactically invalid TOML
    let invalid_payload = "x".repeat(256 * 1024);
    let invalid_toml = format!("key = \"{invalid_payload}");

    // Arrange: >256 KiB single-line budget-exceeding TOML (passes prescan's 3*N token cap,
    // hits StructuredBudget during `.deserialize(de)` so `format_toml_error` handles it).
    let count = 135_000;
    let mut budget_toml = String::with_capacity(count * 2 + 16);
    budget_toml.push_str("items = [");
    for idx in 0..count {
        if idx > 0 {
            budget_toml.push(',');
        }
        budget_toml.push('1');
    }
    budget_toml.push(']');
    assert!(budget_toml.len() >= 256 * 1024);

    // Act
    let invalid_err = parse_structured_to_json(&invalid_toml, "bad.toml", "bad.toml").unwrap_err();
    let budget_err = parse_structured_to_json(&budget_toml, "big.toml", "big.toml").unwrap_err();

    // Assert
    for (label, err, expected_substr) in [
        ("invalid", invalid_err, "line 1, column"),
        ("budget", budget_err, "maximum node count"),
    ] {
        let ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            detail,
            ..
        } = err
        else {
            panic!("expected Broken error for {label}, got {err:?}");
        };
        assert!(
            detail.len() < 512,
            "{label} TOML error detail exceeded 512 bytes ({} bytes): {detail}",
            detail.len()
        );
        assert!(
            !detail.contains("^^^"),
            "{label} TOML error detail must not contain caret underlines: {detail}"
        );
        assert!(
            !detail.contains("xxxxxxxxxxxxxxxx"),
            "{label} TOML error detail must not echo raw source line: {detail}"
        );
        assert!(
            !detail.contains("1,1,1,1,1,1"),
            "{label} TOML error detail must not echo raw array line: {detail}"
        );
        assert!(
            detail.contains(expected_substr),
            "{label} TOML error detail missing {expected_substr:?}: {detail}"
        );
    }
}

#[test]
fn test_large_adversarial_yaml_and_toml_reject_fast_via_prescan() {
    // Arrange: 1 MiB deep YAML flow + 1 MiB TOML giant array
    let yaml_1mib = format!("{}{}", "[".repeat(524_288), "]".repeat(524_288));
    let mut toml_1mib = String::with_capacity(1_048_576 + 16);
    toml_1mib.push_str("a=[");
    for idx in 0..524_288 {
        if idx > 0 {
            toml_1mib.push(',');
        }
        toml_1mib.push('1');
    }
    toml_1mib.push(']');

    // Act
    let start = Instant::now();
    let yaml_err = parse_structured_to_json(&yaml_1mib, "deep.yaml", "deep.yaml").unwrap_err();
    let toml_err = parse_structured_to_json(&toml_1mib, "giant.toml", "giant.toml").unwrap_err();
    let elapsed = start.elapsed();

    // Assert
    assert!(matches!(
        yaml_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ref detail,
            ..
        } if detail.contains("YAML nesting depth exceeds limit")
    ));
    assert!(matches!(
        toml_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ref detail,
            ..
        } if detail.contains("maximum node count")
    ));
    assert!(
        elapsed < Duration::from_millis(100),
        "1 MiB adversarial YAML/TOML rejection took too long: {elapsed:?}"
    );
}

#[test]
fn test_json_and_yaml_parse_errors_stay_bounded_for_oversized_invalid_inputs() {
    // Arrange: oversized invalid JSON string + oversized invalid YAML key/tag
    let huge_json = format!("{{\"k\":\"{}\"}} trailing", "J".repeat(100_000));
    let huge_yaml = format!("!{}\n  a: [unclosed", "Y".repeat(100_000));

    // Act
    let json_err = parse_structured_to_json(&huge_json, "bad.json", "bad.json").unwrap_err();
    let yaml_err = parse_structured_to_json(&huge_yaml, "bad.yaml", "bad.yaml").unwrap_err();

    // Assert
    for (label, err, expected_prefix) in [
        ("JSON", json_err, "invalid JSON: "),
        ("YAML", yaml_err, "invalid YAML: "),
    ] {
        let ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            detail,
            ..
        } = err
        else {
            panic!("expected Broken error for {label}, got {err:?}");
        };
        assert!(
            detail.starts_with(expected_prefix),
            "{label} error missing prefix {expected_prefix:?}: {detail}"
        );
        assert!(
            detail.len() < 512,
            "{label} error detail exceeded 512 bytes ({} bytes)",
            detail.len()
        );
    }
}

#[test]
fn test_pretty_json_snapshot_prefix_matches_full_pretty_and_bounds_deep_amplification() {
    use std::time::{Duration, Instant};

    use crate::extractors::truncate_snapshot;

    // Arrange: small, line-truncated, byte-truncated, and multi-byte UTF-8 boundary JSON values
    let samples = [
        serde_json::json!({"a": 1, "b": [true, "hi"]}),
        serde_json::json!((0..80).collect::<Vec<i32>>()),
        serde_json::json!({"wide": "x".repeat(4_000), "tail": 1}),
        serde_json::json!({"utf8": "é".repeat(1_500), "after": "ok"}),
    ];

    // Act & Assert: byte-for-byte parity with full serde_json::to_string_pretty + truncate_snapshot
    for sample in &samples {
        let full = serde_json::to_string_pretty(sample).unwrap();
        let expected = truncate_snapshot(&full, MAX_SNAPSHOT_LINES, MAX_SNAPSHOT_BYTES);
        let prefix = pretty_json_snapshot_prefix(sample).unwrap();
        let actual = truncate_snapshot(&prefix, MAX_SNAPSHOT_LINES, MAX_SNAPSHOT_BYTES);
        assert_eq!(actual, expected);
        assert!(prefix.len() <= MAX_SNAPSHOT_BYTES + 4);
    }

    // Arrange: deep 100-level JSON wrapping a 10,000-element array (~20 KiB raw, >2 MiB pretty)
    let mut deep = JsonValue::Array(vec![JsonValue::from(1); 10_000]);
    for _ in 0..100 {
        let mut obj = JsonMap::new();
        obj.insert("k".to_owned(), deep);
        deep = JsonValue::Object(obj);
    }

    // Act: 50 repeated extractions against the deep subtree stay bounded and fast
    let start = Instant::now();
    for _ in 0..50 {
        let ev = extract_from_json(&deep, "deep.json", None, SliceKind::Body, false).unwrap();
        assert!(ev.snapshot_truncated);
        assert!(ev.snapshot.as_deref().unwrap().len() <= MAX_SNAPSHOT_BYTES);
    }
    let elapsed = start.elapsed();

    // Assert
    assert!(
        elapsed < Duration::from_millis(500),
        "50 deep pretty JSON extractions took too long: {elapsed:?}"
    );
}

#[test]
fn test_json_bounded_strips_leading_utf8_bom() {
    // Arrange & Act
    let (bom_val, _) = parse_json_bounded("\u{FEFF}{\"k\": 1}\n", "bom.json").unwrap();
    let (plain_val, _) = parse_json_bounded("{\"k\": 1}\n", "plain.json").unwrap();

    // Assert
    assert_eq!(bom_val, plain_val);
}

#[test]
fn test_json_arbitrary_precision_integers_sentinel_literal_and_float_overflow() {
    // Arrange: integers beyond 2^53 and 2^64, literal serde_json private key, non-finite 1e400
    let big_a = r#"{"a":9007199254740993,"b":18446744073709551617,"c":-18446744073709551617}"#;
    let big_b = r#"{"a":9007199254740994,"b":18446744073709551618,"c":-18446744073709551618}"#;
    let literal_sentinel = r#"{"obj":{"$serde_json::private::Number":"123","extra":1}}"#;
    let literal_single = r#"{"obj":{"$serde_json::private::Number":"123"}}"#;
    let literal_escaped = r#"{"obj":{"\u0024serde_json::private::Number":"123"}}"#;
    let overflow_float = r#"{"v":1e400}"#;

    // Act
    let (val_a, _) = parse_json_bounded(big_a, "a.json").unwrap();
    let (val_b, _) = parse_json_bounded(big_b, "b.json").unwrap();
    let (lit_val, _) = parse_json_bounded(literal_sentinel, "lit.json").unwrap();
    let (lit_single, _) = parse_json_bounded(literal_single, "lit1.json").unwrap();
    let (lit_escaped, _) = parse_json_bounded(literal_escaped, "lit2.json").unwrap();
    let overflow_err = parse_json_bounded(overflow_float, "ovf.json").unwrap_err();

    // Assert: distinct big ints never collapse to the same f64 representation
    assert_ne!(val_a, val_b);
    assert_eq!(serde_json::to_string(&val_a).unwrap(), big_a);
    assert_eq!(serde_json::to_string(&val_b).unwrap(), big_b);
    assert_eq!(
        serde_json::to_string(&lit_val).unwrap(),
        r#"{"obj":{"$serde_json::private::Number":"123","extra":1}}"#
    );
    assert_eq!(
        serde_json::to_string(&lit_single).unwrap(),
        r#"{"obj":{"$serde_json::private::Number":"123"}}"#
    );
    assert_eq!(lit_escaped, lit_single);
    assert!(matches!(
        overflow_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ref detail,
            ..
        } if detail.contains("invalid JSON")
    ));
}

#[test]
fn test_json_duplicate_keys_and_toml_sentinel_collisions_fail_closed() {
    // Arrange & Act
    let dup_json = parse_json_bounded(r#"{"timeout": 30, "timeout": 60}"#, "dup.json").unwrap_err();
    let toml_dt_sentinel =
        parse_toml_bounded("[d]\n\"$toml_datetime\" = \"1979-05-27\"\n", "dt.toml").unwrap_err();
    let toml_float_sentinel =
        parse_toml_bounded("[f]\n\"$float\" = \"nan\"\n", "fl.toml").unwrap_err();

    // Assert
    assert!(matches!(
        dup_json,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ref detail,
            ..
        } if detail.contains("duplicate key")
    ));
    assert!(matches!(
        toml_dt_sentinel,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ref detail,
            ..
        } if detail.contains("reserved internal sentinel")
    ));
    assert!(matches!(
        toml_float_sentinel,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ref detail,
            ..
        } if detail.contains("reserved internal sentinel")
    ));

    // Literal `$__toml_private_datetime` table must remain distinct from a real TOML datetime
    // and remain directly queryable via quoted selector.
    let (real_dt, _) = parse_toml_bounded("ts = 2024-01-01\n", "real.toml").unwrap();
    let (lit_tbl, _) = parse_toml_bounded(
        "[ts]\n\"$__toml_private_datetime\" = \"2024-01-01\"\n",
        "lit.toml",
    )
    .unwrap();
    assert_ne!(real_dt, lit_tbl);
    assert_eq!(lit_tbl["ts"]["$__toml_private_datetime"], "2024-01-01");
}
