use std::fs;
use std::path::Path;

use tempfile::TempDir;

use super::*;
use crate::extractors::structured::tests::StructuredConfigExtractor;

#[test]
fn test_parse_key_path_supports_dots_indices_and_quoted_keys() {
    // Arrange
    let expected = vec![
        KeySegment::Key("queue".into()),
        KeySegment::Key("items".into()),
        KeySegment::Index(0),
        KeySegment::QuotedKey("foo.bar".into()),
    ];

    // Act
    let parsed = parse_key_path(r#"queue.items[0]["foo.bar"]"#).unwrap();

    // Assert
    assert_eq!(parsed, expected);
}

#[test]
fn test_yaml_keyed_list_predicates_survive_step_insertion_and_reordering() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let wf_before = dir.path().join("before.yml");
    let wf_after = dir.path().join("after.yml");
    fs::write(
        &wf_before,
        concat!(
            "jobs:\n",
            "  test:\n",
            "    steps:\n",
            "      - name: Set up Bun\n",
            "        uses: oven-sh/setup-bun@v2\n",
            "      - id: coverage-html\n",
            "        name: Upload coverage\n",
            "        uses: actions/upload-artifact@v4\n",
            "        with:\n",
            "          path: backend/htmlcov\n",
        ),
    )
    .unwrap();
    fs::write(
        &wf_after,
        concat!(
            "jobs:\n",
            "  test:\n",
            "    steps:\n",
            "      - name: Checkout\n",
            "        uses: actions/checkout@v4\n",
            "      - id: coverage-html\n",
            "        name: Upload coverage\n",
            "        uses: actions/upload-artifact@v4\n",
            "        with:\n",
            "          path: backend/htmlcov\n",
            "      - name: Set up Bun\n",
            "        uses: oven-sh/setup-bun@v2\n",
        ),
    )
    .unwrap();
    let get = |path: &Path, rel: &str, sel: &str| {
        StructuredConfigExtractor::extract(path, rel, Some(sel), SliceKind::Value).unwrap()
    };

    // Act
    let cov_a = get(
        &wf_before,
        "before.yml",
        r#"jobs.test.steps[id="coverage-html"].with.path"#,
    );
    let cov_b = get(
        &wf_after,
        "after.yml",
        "jobs.test.steps[id=coverage-html].with.path",
    );
    let bun_a = get(
        &wf_before,
        "before.yml",
        r#"jobs.test.steps[name="Set up Bun"].uses"#,
    );
    let bun_b = get(
        &wf_after,
        "after.yml",
        "jobs.test.steps[name='Set up Bun'].uses",
    );
    let uses_re = get(
        &wf_after,
        "after.yml",
        r#"jobs.test.steps[uses~="^actions/upload-artifact@"].with.path"#,
    );

    // Assert
    assert_eq!(cov_a.canonical, "\"backend/htmlcov\"");
    assert_eq!(cov_a.sig, cov_b.sig);
    assert_eq!(bun_a.canonical, "\"oven-sh/setup-bun@v2\"");
    assert_eq!(bun_a.sig, bun_b.sig);
    assert_eq!(uses_re.sig, cov_a.sig);
}

#[test]
fn test_toml_and_json_regex_and_scalar_predicates_with_error_semantics() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let toml_f = dir.path().join("pyproject.toml");
    let json_f = dir.path().join("services.json");
    fs::write(
        &toml_f,
        concat!(
            "[dependency-groups]\n",
            "dev = [\n",
            "  \"pytest>=8.0\",\n",
            "  \"prek>=0.3.0,<1.0.0\",\n",
            "  \"ruff>=0.9.0\",\n",
            "]\n",
        ),
    )
    .unwrap();
    fs::write(
        &json_f,
        r#"{"services":[{"name":"api","port":8080,"enabled":true},{"name":"worker","port":9090,"enabled":true}]}"#,
    )
    .unwrap();
    let val = |path: &Path, rel: &str, sel: &str| {
        StructuredConfigExtractor::extract(path, rel, Some(sel), SliceKind::Value)
    };

    // Act
    let prek_escaped = val(
        &toml_f,
        "pyproject.toml",
        r#"dependency-groups.dev[~="^prek\\b"]"#,
    )
    .unwrap();
    let prek_single = val(
        &toml_f,
        "pyproject.toml",
        "dependency-groups.dev[~='^prek[>=<]']",
    )
    .unwrap();
    let port_match = val(&json_f, "services.json", "services[port=8080].name").unwrap();
    let multi_ambig = val(&json_f, "services.json", "services[enabled=true].name");
    let multi_exists = StructuredConfigExtractor::extract(
        &json_f,
        "services.json",
        Some("services[enabled=true]"),
        SliceKind::Exists,
    )
    .unwrap();
    let zero_match = val(
        &toml_f,
        "pyproject.toml",
        r#"dependency-groups.dev[~="^nonexistent"]"#,
    );
    let bad_regex = val(
        &toml_f,
        "pyproject.toml",
        r#"dependency-groups.dev[~="[unclosed"]"#,
    );

    // Assert
    assert_eq!(prek_escaped.canonical, "\"prek>=0.3.0,<1.0.0\"");
    assert_eq!(prek_escaped.sig, prek_single.sig);
    assert_eq!(port_match.canonical, "\"api\"");
    assert_eq!(multi_exists.canonical, "exists");
    assert!(matches!(
        multi_ambig,
        Err(ClaimLockError::TargetResolution {
            kind: IssueKind::AmbiguousTarget,
            ..
        })
    ));
    assert!(matches!(
        zero_match,
        Err(ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ..
        })
    ));
    assert!(matches!(
        bad_regex,
        Err(ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ..
        })
    ));
}

#[test]
fn test_dotted_key_fallback_preserves_nested_lookup_and_resolves_prefix_runs() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let cfg = dir.path().join("dotted.json");
    fs::write(
        &cfg,
        r#"{"nested":{"a":{"b":"nested_ab"}},"flat":{"a.b":{"c":"flat_abc"},"x.y.z":"xyz"}}"#,
    )
    .unwrap();

    // Act
    let nested = StructuredConfigExtractor::extract(
        &cfg,
        "dotted.json",
        Some("nested.a.b"),
        SliceKind::Value,
    )
    .unwrap();
    let prefix_run = StructuredConfigExtractor::extract(
        &cfg,
        "dotted.json",
        Some("flat.a.b.c"),
        SliceKind::Value,
    )
    .unwrap();
    let full_run = StructuredConfigExtractor::extract(
        &cfg,
        "dotted.json",
        Some("flat.x.y.z"),
        SliceKind::Value,
    )
    .unwrap();
    let missing = StructuredConfigExtractor::extract(
        &cfg,
        "dotted.json",
        Some("flat.a.missing"),
        SliceKind::Value,
    );

    // Assert
    assert_eq!(nested.canonical, "\"nested_ab\"");
    assert_eq!(prefix_run.canonical, "\"flat_abc\"");
    assert_eq!(full_run.canonical, "\"xyz\"");
    assert!(matches!(
        missing,
        Err(ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ..
        })
    ));
}

#[test]
fn test_json_lookup_backtracks_shadowed_and_greedy_dotted_keys_and_respects_quoted_keys() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let cfg = dir.path().join("tricky.json");
    fs::write(
        &cfg,
        concat!(
            "{\"maven\":\"3.9\",\"maven.compiler.release\":\"21\",",
            "\"a.b\":{\"c\":{\"d\":1}},\"a.b.c\":{\"x\":2},",
            "\"only.dotted\":9}\n",
        ),
    )
    .unwrap();

    // Act
    let shadowed = StructuredConfigExtractor::extract(
        &cfg,
        "tricky.json",
        Some("maven.compiler.release"),
        SliceKind::Value,
    )
    .unwrap();
    let backtrack =
        StructuredConfigExtractor::extract(&cfg, "tricky.json", Some("a.b.c.d"), SliceKind::Value)
            .unwrap();
    let quoted_must_not_join = StructuredConfigExtractor::extract(
        &cfg,
        "tricky.json",
        Some(r#"["only"]["dotted"]"#),
        SliceKind::Value,
    );

    // Assert
    assert_eq!(shadowed.canonical, "\"21\"");
    assert_eq!(backtrack.canonical, "1");
    assert!(matches!(
        quoted_must_not_join,
        Err(ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ..
        })
    ));
}

#[test]
fn test_dotted_key_candidates_preserves_longest_match_first_and_yaml_float_keys() {
    // Arrange: all three overlapping dotted prefixes exist, with distinct values
    let root: JsonValue = serde_json::json!({
        "a.b": { "c": { "d": "from_ab", "e": "fallback_ab" } },
        "a.b.c": { "d": "from_abc" },
        "a.b.c.d": "from_abcd",
        "$yaml_number:1.5": "yaml_float"
    });
    let obj = root.as_object().unwrap();

    // Act
    let segs_abcd = parse_key_path("a.b.c.d").unwrap();
    let candidates = dotted_key_candidates(obj, &segs_abcd, 0);
    let longest_win =
        lookup_json_path(&root, &segs_abcd, SliceKind::Value, "t#a.b.c.d", false).unwrap();

    let segs_backtrack = parse_key_path("a.b.c.e").unwrap();
    let backtracked =
        lookup_json_path(&root, &segs_backtrack, SliceKind::Value, "t#a.b.c.e", false).unwrap();

    let segs_float = parse_key_path("1.5").unwrap();
    let yaml_float =
        lookup_json_path(&root, &segs_float, SliceKind::Value, "t#1.5", false).unwrap();

    // Assert: longest dotted match is returned first, followed by shorter matches in descending order
    assert_eq!(candidates.len(), 3);
    assert_eq!(
        candidates[0],
        (&JsonValue::String("from_abcd".to_owned()), 4)
    );
    assert_eq!(candidates[1].1, 3);
    assert_eq!(candidates[2].1, 2);
    assert_eq!(longest_win, &JsonValue::String("from_abcd".to_owned()));
    assert_eq!(backtracked, &JsonValue::String("fallback_ab".to_owned()));
    assert_eq!(yaml_float, &JsonValue::String("yaml_float".to_owned()));
}

#[test]
fn test_deep_non_dotted_selector_avoids_quadratic_backtracking() {
    // Arrange: build a deep non-dotted nested object within the segment cap (no dotted keys anywhere)
    let depth = MAX_KEY_PATH_SEGMENTS - 1;
    let mut node = JsonValue::String("leaf".to_owned());
    for level in (0..depth).rev() {
        let mut map = JsonMap::new();
        map.insert(format!("k{level}"), node);
        node = JsonValue::Object(map);
    }

    let valid_segments: Vec<KeySegment> = (0..depth)
        .map(|level| KeySegment::Key(format!("k{level}")))
        .collect();
    let mut miss_segments = valid_segments.clone();
    miss_segments.push(KeySegment::Key("missing".to_owned()));

    // Also test a 2,000-segment run against an object with a short dotted key (bounded by MAX_KEY_PATH_SEGMENTS)
    let mut short_dotted_obj = JsonMap::new();
    short_dotted_obj.insert("s0.s1".to_owned(), JsonValue::from(42));
    let long_segments: Vec<KeySegment> = (0..2_000)
        .map(|idx| KeySegment::Key(format!("s{idx}")))
        .collect();

    // Act
    let found = lookup_json_path(&node, &valid_segments, SliceKind::Value, "deep", false).unwrap();
    let miss =
        lookup_json_path(&node, &miss_segments, SliceKind::Value, "deep", false).unwrap_err();
    let no_dotted = dotted_key_candidates(node.as_object().unwrap(), &miss_segments, 0);
    let capped = dotted_key_candidates(&short_dotted_obj, &long_segments, 0);

    // Assert
    assert_eq!(found, &JsonValue::String("leaf".to_owned()));
    assert!(matches!(
        miss,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ..
        }
    ));
    assert_eq!(no_dotted, Vec::new());
    assert_eq!(capped, vec![(&JsonValue::from(42), 2)]);
}

#[test]
fn test_scalar_regex_predicate_matches_non_string_scalars_and_ignores_containers() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let ports_f = dir.path().join("ports.json");
    fs::write(&ports_f, r#"{"ports":[8080,9090]}"#).unwrap();
    let mixed = serde_json::json!({
        "vals": [true, false, null, [1, 2], {"k": "v"}, 42],
        "objs": [
            {"v": null, "tag": "nil"},
            {"v": false, "tag": "off"},
            {"v": [1], "tag": "arr"},
            {"v": {"a": 1}, "tag": "obj"}
        ]
    });

    // Act
    let port_re = StructuredConfigExtractor::extract(
        &ports_f,
        "ports.json",
        Some(r#"ports[~="^80"]"#),
        SliceKind::Value,
    )
    .unwrap();
    let null_re = lookup_json_path(
        &mixed,
        &parse_key_path(r#"vals[~="^null$"]"#).unwrap(),
        SliceKind::Value,
        "m#vals",
        false,
    )
    .unwrap();
    let bool_re = lookup_json_path(
        &mixed,
        &parse_key_path(r#"vals[~="^true$"]"#).unwrap(),
        SliceKind::Value,
        "m#vals",
        false,
    )
    .unwrap();
    let obj_null_eq = lookup_json_path(
        &mixed,
        &parse_key_path("objs[v=null].tag").unwrap(),
        SliceKind::Value,
        "m#objs",
        false,
    )
    .unwrap();
    let obj_false_eq = lookup_json_path(
        &mixed,
        &parse_key_path("objs[v=false].tag").unwrap(),
        SliceKind::Value,
        "m#objs",
        false,
    )
    .unwrap();

    // Assert
    assert_eq!(port_re.canonical, "8080");
    assert_eq!(null_re, &JsonValue::Null);
    assert_eq!(bool_re, &JsonValue::Bool(true));
    assert_eq!(obj_null_eq, &JsonValue::String("nil".to_owned()));
    assert_eq!(obj_false_eq, &JsonValue::String("off".to_owned()));
}

#[test]
fn test_parse_key_path_and_lookup_reject_malformed_paths_and_predicates() {
    // Arrange
    let cases: &[(&str, &str)] = &[
        ("", "selector cannot be empty"),
        (".a", "invalid dot in key path"),
        ("a.", "invalid dot in key path"),
        ("a..b", "invalid dot in key path"),
        ("items[", "unclosed '['"),
        ("items[0", "unclosed '['"),
        ("items[id=foo", "unclosed '['"),
        (r#"items["unclosed"#, "unclosed quoted string"),
        (r#"items["k"extra]"#, "invalid quoted key bracket"),
        (r#"items[id="v"extra]"#, "unclosed predicate bracket"),
        (r#"items[~="^a"extra]"#, "unclosed regex predicate"),
        ("items[=val]", "missing key before '='"),
        ("items[   =val]", "missing key before '='"),
        ("items[id=]", "empty predicate value"),
        ("items[id=   ]", "empty predicate value"),
        ("items[~=bare]", "requires a quoted pattern"),
        ("items[id~=bare]", "requires a quoted pattern"),
        (r#"items[~=""]"#, "empty regex predicate"),
        (r#"items[id~=""]"#, "empty regex predicate"),
        ("items[id>1]", "invalid array index"),
        ("items[id<1]", "invalid array index"),
        ("items[abc]", "invalid array index"),
        ("items[-1]", "invalid array index"),
    ];
    let root = serde_json::json!({
        "items": [{"name": "api"}],
        "scalar": "plain"
    });

    // Act & Assert: malformed syntax cases
    for &(selector, expected_substr) in cases {
        let err = parse_key_path(selector).unwrap_err();
        assert!(
            err.contains(expected_substr),
            "selector={selector:?}: expected {expected_substr:?} in {err:?}"
        );
    }

    // Invalid regex in keyed predicate `[key~="..."]`
    let bad_key_re_segs = parse_key_path(r#"items[name~="(unclosed"]"#).unwrap();
    let bad_key_re_err =
        lookup_json_path(&root, &bad_key_re_segs, SliceKind::Value, "t#re", false).unwrap_err();
    assert!(matches!(
        bad_key_re_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ref detail,
            ..
        } if detail.contains("invalid regex predicate")
    ));

    // Non-object key traversal returns Broken
    let scalar_key_segs = parse_key_path("scalar.child").unwrap();
    let scalar_key_err = lookup_json_path(
        &root,
        &scalar_key_segs,
        SliceKind::Value,
        "t#scalar.child",
        false,
    )
    .unwrap_err();
    assert!(matches!(
        scalar_key_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ref detail,
            ..
        } if detail.contains("key 'child' not found")
    ));
}

#[test]
fn test_lookup_json_path_enforces_max_backtrack_steps_cap() {
    // Arrange: binary dotted tree of depth D consumes exactly (2^D - 1) backtrack steps on miss.
    // With MAX_LOOKUP_BACKTRACK_STEPS == 256, depth 8 consumes 255 steps leaving 1 step for the
    // sibling dotted branch "k.x", whereas depth 9 exhausts all 256 steps and aborts before "k.x".
    fn build_backtrack_trap(depth: usize) -> JsonValue {
        if depth == 0 {
            return serde_json::json!({"nope": true});
        }
        let child = build_backtrack_trap(depth - 1);
        let mut map = JsonMap::new();
        map.insert("a".to_owned(), child.clone());
        map.insert("a.a".to_owned(), child);
        JsonValue::Object(map)
    }

    fn build_nested_target(a_count: usize) -> JsonValue {
        let mut node = serde_json::json!({"z": "reached"});
        for _ in 0..a_count {
            let mut map = JsonMap::new();
            map.insert("a".to_owned(), node);
            node = JsonValue::Object(map);
        }
        node
    }

    fn build_fixture(depth: usize) -> (JsonValue, Vec<KeySegment>) {
        let a_count = depth * 2;
        let mut root = JsonMap::new();
        let mut k_map = JsonMap::new();
        k_map.insert("x".to_owned(), build_backtrack_trap(depth));
        root.insert("k".to_owned(), JsonValue::Object(k_map));
        root.insert("k.x".to_owned(), build_nested_target(a_count));

        let mut segs = vec![KeySegment::Key("k".into()), KeySegment::Key("x".into())];
        segs.extend((0..a_count).map(|_| KeySegment::Key("a".into())));
        segs.push(KeySegment::Key("z".into()));
        (JsonValue::Object(root), segs)
    }

    assert_eq!(MAX_LOOKUP_BACKTRACK_STEPS, 256);
    let (root_within_cap, segs_within_cap) = build_fixture(8);
    let (root_over_cap, segs_over_cap) = build_fixture(9);

    // Act
    let within = lookup_json_path(
        &root_within_cap,
        &segs_within_cap,
        SliceKind::Value,
        "cap#ok",
        false,
    )
    .unwrap();
    let capped = lookup_json_path(
        &root_over_cap,
        &segs_over_cap,
        SliceKind::Value,
        "cap#exceeded",
        false,
    )
    .unwrap_err();

    // Assert
    assert_eq!(within, &JsonValue::String("reached".to_owned()));
    assert!(matches!(
        capped,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ..
        }
    ));
}

#[test]
fn test_lookup_json_path_out_of_bounds_and_non_array_index_errors() {
    // Arrange
    let root = serde_json::json!({
        "items": ["first", "second"],
        "obj": {"a": 1},
        "num": 7
    });

    // Act
    let ok_last = lookup_json_path(
        &root,
        &parse_key_path("items[1]").unwrap(),
        SliceKind::Value,
        "t#items[1]",
        false,
    )
    .unwrap();
    let oob_err = lookup_json_path(
        &root,
        &parse_key_path("items[2]").unwrap(),
        SliceKind::Value,
        "t#items[2]",
        false,
    )
    .unwrap_err();
    let obj_idx_err = lookup_json_path(
        &root,
        &parse_key_path("obj[0]").unwrap(),
        SliceKind::Value,
        "t#obj[0]",
        false,
    )
    .unwrap_err();
    let scalar_idx_err = lookup_json_path(
        &root,
        &parse_key_path("num[0]").unwrap(),
        SliceKind::Value,
        "t#num[0]",
        false,
    )
    .unwrap_err();

    // Assert
    assert_eq!(ok_last, &JsonValue::String("second".to_owned()));
    assert!(matches!(
        oob_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ref detail,
            ..
        } if detail.contains("array index [2] out of bounds")
    ));
    assert!(matches!(
        obj_idx_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ref detail,
            ..
        } if detail.contains("array index [0] out of bounds")
    ));
    assert!(matches!(
        scalar_idx_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ref detail,
            ..
        } if detail.contains("array index [0] out of bounds")
    ));
}

#[test]
fn test_typed_yaml_keys_null_true_false_in_unquoted_quoted_and_predicate_lookups() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let yaml_f = dir.path().join("typed_keys.yaml");
    fs::write(
        &yaml_f,
        concat!(
            "typed:\n",
            "  null: empty_val\n",
            "  true: yes_val\n",
            "  false: no_val\n",
            "  42: answer\n",
            "precedence:\n",
            "  \"true\": str_true\n",
            "  true: bool_true\n",
            "items:\n",
            "  - true: on_val\n",
            "    null: nil_tag\n",
            "    name: first\n",
            "  - true: off_val\n",
            "    null: other_tag\n",
            "    name: second\n",
        ),
    )
    .unwrap();
    let get = |sel: &str| {
        StructuredConfigExtractor::extract(&yaml_f, "typed_keys.yaml", Some(sel), SliceKind::Value)
            .unwrap()
    };

    // Act
    let k_null = get("typed.null");
    let k_true = get("typed.true");
    let k_false = get("typed.false");
    let k_num = get("typed.42");
    let q_null = get(r#"typed["null"]"#);
    let q_true = get(r#"typed["true"]"#);
    let q_false = get(r#"typed["false"]"#);
    let ambig_err = StructuredConfigExtractor::extract(
        &yaml_f,
        "typed_keys.yaml",
        Some("precedence.true"),
        SliceKind::Value,
    )
    .unwrap_err();
    let str_quoted = get(r#"precedence["true"]"#);
    let pred_bool = get("items[true=on_val].name");
    let pred_null = get("items[null=other_tag].name");
    let missing_typed = StructuredConfigExtractor::extract(
        &yaml_f,
        "typed_keys.yaml",
        Some("typed.missing"),
        SliceKind::Value,
    )
    .unwrap_err();

    // Assert
    assert_eq!(k_null.canonical, "\"empty_val\"");
    assert_eq!(k_true.canonical, "\"yes_val\"");
    assert_eq!(k_false.canonical, "\"no_val\"");
    assert_eq!(k_num.canonical, "\"answer\"");
    assert_eq!(q_null.canonical, k_null.canonical);
    assert_eq!(q_true.canonical, k_true.canonical);
    assert_eq!(q_false.canonical, k_false.canonical);
    assert!(matches!(
        ambig_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::AmbiguousTarget,
            ..
        }
    ));
    assert_eq!(str_quoted.canonical, "\"str_true\"");
    assert_eq!(pred_bool.canonical, "\"first\"");
    assert_eq!(pred_null.canonical, "\"second\"");
    assert!(matches!(
        missing_typed,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ..
        }
    ));
}

#[test]
fn test_key_path_caps_xml_singleton_predicates_and_allows_legitimate_chained_predicates() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let single_xml = dir.path().join("single.xml");
    let multi_xml = dir.path().join("multi.xml");
    fs::write(&single_xml, "<item id=\"1\" env=\"prod\">matched</item>\n").unwrap();
    fs::write(
        &multi_xml,
        concat!(
            "<root>\n",
            "  <item id=\"1\" env=\"prod\">prod-one</item>\n",
            "  <item id=\"2\" env=\"dev\">dev-two</item>\n",
            "</root>\n",
        ),
    )
    .unwrap();

    let chained_20k = format!("item{}", r#"[@id="1"]"#.repeat(20_000));
    let exact_segment_cap = format!("item{}", r#"[@id="1"]"#.repeat(MAX_KEY_PATH_SEGMENTS - 1));
    let over_segment_cap = format!("item{}", r#"[@id="1"]"#.repeat(MAX_KEY_PATH_SEGMENTS));
    let synthetic_over_cap: Vec<KeySegment> = std::iter::once(KeySegment::Key("item".into()))
        .chain((0..MAX_KEY_PATH_SEGMENTS).map(|_| KeySegment::PredicateEq {
            key: "@id".into(),
            value: "1".into(),
        }))
        .collect();
    let synthetic_root = serde_json::json!({"item": {"@id": "1", "@env": "prod"}});

    // Act
    let xml_20k_err = StructuredConfigExtractor::extract(
        &single_xml,
        "single.xml",
        Some(&chained_20k),
        SliceKind::Value,
    )
    .unwrap_err();
    let exact_segs = parse_key_path(&exact_segment_cap).unwrap();
    let over_segs_err = parse_key_path(&over_segment_cap).unwrap_err();
    let lookup_guard_err = lookup_json_path(
        &synthetic_root,
        &synthetic_over_cap,
        SliceKind::Value,
        "single.xml#over",
        true,
    )
    .unwrap_err();
    let two_pred_single = StructuredConfigExtractor::extract(
        &single_xml,
        "single.xml",
        Some(r##"item[@id="1"][@env="prod"]["#text"]"##),
        SliceKind::Value,
    )
    .unwrap();
    let two_pred_multi = StructuredConfigExtractor::extract(
        &multi_xml,
        "multi.xml",
        Some(r##"root.item[@id="1"][@env="prod"]["#text"]"##),
        SliceKind::Value,
    )
    .unwrap();

    // Assert
    assert!(matches!(
        xml_20k_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ref detail,
            ..
        } if detail.contains("maximum of 4096 bytes")
    ));
    assert_eq!(exact_segs.len(), MAX_KEY_PATH_SEGMENTS);
    assert!(over_segs_err.contains("maximum of 256 segments"));
    assert!(matches!(
        lookup_guard_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ref detail,
            ..
        } if detail.contains("maximum of 256 segments")
    ));
    assert_eq!(two_pred_single.canonical, "\"matched\"");
    assert_eq!(two_pred_multi.canonical, "\"prod-one\"");
}

#[test]
fn test_key_path_caps_chained_regex_predicates() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let single_xml = dir.path().join("single.xml");
    fs::write(&single_xml, "<item id=\"1\" env=\"prod\">matched</item>\n").unwrap();
    let exact_regex_cap = format!(
        "item{}{}",
        r#"[@id~="^1$"]"#.repeat(MAX_REGEX_PREDICATES / 2),
        r#"[~="^1$"]"#.repeat(MAX_REGEX_PREDICATES - MAX_REGEX_PREDICATES / 2)
    );
    let over_regex_cap_keyed =
        format!("item{}", r#"[@id~="^1$"]"#.repeat(MAX_REGEX_PREDICATES + 1));
    let over_regex_cap_scalar = format!("item{}", r#"[~="^1$"]"#.repeat(MAX_REGEX_PREDICATES + 1));

    // Act
    let exact_re_segs = parse_key_path(&exact_regex_cap).unwrap();
    let over_re_keyed_err = StructuredConfigExtractor::extract(
        &single_xml,
        "single.xml",
        Some(&over_regex_cap_keyed),
        SliceKind::Value,
    )
    .unwrap_err();
    let over_re_scalar_err = parse_key_path(&over_regex_cap_scalar).unwrap_err();

    // Assert
    assert_eq!(exact_re_segs.len(), MAX_REGEX_PREDICATES + 1);
    assert!(matches!(
        over_re_keyed_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ref detail,
            ..
        } if detail.contains("maximum of 16 regex predicates")
    ));
    assert!(over_re_scalar_err.contains("maximum of 16 regex predicates"));
}

fn build_regex_backtrack_leaf(chain_len: usize, tail_value: &str) -> JsonValue {
    let mut node = serde_json::json!([tail_value]);
    for i in (0..chain_len).rev() {
        let mut obj = JsonMap::new();
        obj.insert(
            "tag".to_owned(),
            JsonValue::String(format!("ok-{i:02}-abc")),
        );
        obj.insert("n".to_owned(), node);
        node = JsonValue::Array(vec![JsonValue::Object(obj)]);
    }
    node
}

fn build_ambiguous_dotted_tree(
    depth: usize,
    all_dotted: bool,
    win_leaf: &JsonValue,
    miss_leaf: &JsonValue,
) -> JsonValue {
    if depth == 0 {
        return if all_dotted {
            win_leaf.clone()
        } else {
            miss_leaf.clone()
        };
    }
    let single_child = build_ambiguous_dotted_tree(depth - 1, false, win_leaf, miss_leaf);
    let dotted_child = build_ambiguous_dotted_tree(depth - 1, all_dotted, win_leaf, miss_leaf);
    let mut inner_a = JsonMap::new();
    inner_a.insert("a".to_owned(), single_child);
    let mut map = JsonMap::new();
    map.insert("a".to_owned(), JsonValue::Object(inner_a));
    map.insert("a.a".to_owned(), dotted_child);
    JsonValue::Object(map)
}

#[test]
fn test_lookup_json_path_caches_regex_predicates_across_dotted_key_backtracking() {
    use std::fmt::Write as _;
    use std::time::{Duration, Instant};

    // Arrange: 8-level ambiguous dotted-key tree (`{"a":{"a":...},"a.a":...}`) where all
    // 2^8 = 256 paths consume 16 `"a"` segments and evaluate all 16 chained regex predicates.
    let depth = 8;
    let keyed_chain_len = MAX_REGEX_PREDICATES - 1;
    let win_leaf = build_regex_backtrack_leaf(keyed_chain_len, "winner-2026");
    let miss_leaf = build_regex_backtrack_leaf(keyed_chain_len, "loser-0000");
    let win_tree = build_ambiguous_dotted_tree(depth, true, &win_leaf, &miss_leaf);
    let miss_tree = build_ambiguous_dotted_tree(depth, false, &win_leaf, &miss_leaf);

    let mut base_selector = vec!["a"; depth * 2].join(".");
    for i in 0..keyed_chain_len {
        write!(base_selector, r#"[tag~="^ok-{i:02}-[a-z0-9]{{1,20}}$"].n"#).unwrap();
    }
    let valid_segs =
        parse_key_path(&format!(r#"{base_selector}[~="^winner-[0-9]{{1,8}}$"]"#)).unwrap();
    let invalid_segs = parse_key_path(&format!(r#"{base_selector}[~="[unclosed"]"#)).unwrap();

    // Act: public lookups under wall-clock bound (<200ms) for match, miss, and invalid regex
    let start = Instant::now();
    let matched =
        lookup_json_path(&win_tree, &valid_segs, SliceKind::Value, "re#win", false).unwrap();
    let missed =
        lookup_json_path(&miss_tree, &valid_segs, SliceKind::Value, "re#miss", false).unwrap_err();
    let invalid =
        lookup_json_path(&miss_tree, &invalid_segs, SliceKind::Value, "re#inv", false).unwrap_err();
    let elapsed = start.elapsed();

    // Act: inspect LookupState to prove each regex compiles once (16 total, not 256 * 16 = 4,096)
    let mut win_state = LookupState::new(valid_segs.len());
    let win_ctx = LookupContext {
        segments: &valid_segs,
        slice_kind: SliceKind::Value,
        target_label: "re#count-win",
        allow_singleton_predicate: false,
    };
    let counted_win = lookup_json_path_from(&win_tree, 0, win_ctx, &mut win_state).unwrap();

    let mut inv_state = LookupState::new(invalid_segs.len());
    let inv_ctx = LookupContext {
        segments: &invalid_segs,
        slice_kind: SliceKind::Value,
        target_label: "re#count-inv",
        allow_singleton_predicate: false,
    };
    let counted_inv = lookup_json_path_from(&miss_tree, 0, inv_ctx, &mut inv_state).unwrap_err();

    // Assert
    assert_eq!(matched, &JsonValue::String("winner-2026".to_owned()));
    assert_eq!(counted_win, &JsonValue::String("winner-2026".to_owned()));
    assert_eq!(win_state.backtrack_budget, 1);
    assert_eq!(win_state.regex_compilations, MAX_REGEX_PREDICATES);
    assert_eq!(inv_state.regex_compilations, MAX_REGEX_PREDICATES);
    assert!(matches!(
        missed,
        ClaimLockError::TargetResolution { kind: IssueKind::Broken, ref detail, .. }
            if detail.contains("no array element matched predicate")
    ));
    assert!(matches!(
        invalid,
        ClaimLockError::TargetResolution { kind: IssueKind::Broken, ref detail, .. }
            if detail.contains("invalid regex predicate")
    ));
    assert!(matches!(
        counted_inv,
        ClaimLockError::TargetResolution { kind: IssueKind::Broken, ref detail, .. }
            if detail.contains("invalid regex predicate")
    ));
    assert!(
        elapsed < Duration::from_secs(2),
        "expected cached regex backtracking to complete in <2s, took {elapsed:?}"
    );
}

#[test]
fn test_missing_dotted_queries_on_large_non_dotted_object_avoid_quadratic_scan() {
    use std::time::{Duration, Instant};

    // Arrange: K = 20,000 non-dotted keys and D = 2,000 missing dotted queries (`m{i}.z`)
    let mut map = JsonMap::new();
    for i in 0..20_000usize {
        map.insert(format!("k{i}"), JsonValue::from(i));
    }
    let root = JsonValue::Object(map);
    let queries: Vec<Vec<KeySegment>> = (0..2_000usize)
        .map(|i| parse_key_path(&format!("m{i}.z")).unwrap())
        .collect();

    // Act
    let start = Instant::now();
    for segs in &queries {
        let err = lookup_json_path(&root, segs, SliceKind::Value, "big#miss", false).unwrap_err();
        assert!(matches!(
            err,
            ClaimLockError::TargetResolution {
                kind: IssueKind::Broken,
                ..
            }
        ));
    }
    let elapsed = start.elapsed();

    // Assert
    assert!(
        elapsed < Duration::from_millis(500),
        "expected 2,000 missing dotted queries on 20,000-key object in <500ms, took {elapsed:?}"
    );
}

#[test]
fn test_parse_key_path_enforces_max_selector_bytes() {
    let exact = "a".repeat(MAX_SELECTOR_BYTES);
    let over = "a".repeat(MAX_SELECTOR_BYTES + 1);
    assert_eq!(parse_key_path(&exact), Ok(vec![KeySegment::Key(exact)]));
    let err = parse_key_path(&over).unwrap_err();
    assert!(err.contains("exceeds maximum"), "got: {err}");
}

#[test]
fn test_dotted_key_lookup_bomb_stays_bounded_and_fails_fast_under_budget() {
    use std::time::{Duration, Instant};

    use crate::extractors::structured::StructuredCachedFile;

    // Arrange 1: deep 12-level ambiguous dotted-key tree (`{"a":{"a":...},"a.a":...}`) across 50 misses
    let miss_leaf = JsonValue::Object(JsonMap::new());
    let tree = build_ambiguous_dotted_tree(12, false, &miss_leaf, &miss_leaf);
    let cached = StructuredCachedFile::with_typed_yaml_keys(tree, false);

    // Arrange 2: single wide dotted-key selector with 100-segment candidate expansion hitting lookup cap
    let mut wide_map = JsonMap::new();
    let long_seg = "a".repeat(32);
    let mut nested = JsonValue::Object(JsonMap::new());
    for _ in 0..8usize {
        let mut inner = JsonMap::new();
        inner.insert(long_seg.clone(), nested.clone());
        let mut lvl = JsonMap::new();
        lvl.insert(long_seg.clone(), JsonValue::Object(inner));
        lvl.insert(format!("{long_seg}.{long_seg}"), nested);
        nested = JsonValue::Object(lvl);
    }
    wide_map.insert("root".to_owned(), nested);
    let wide_cached =
        StructuredCachedFile::with_typed_yaml_keys(JsonValue::Object(wide_map), false);
    let wide_sel = format!("root.{}.missing", vec![long_seg.as_str(); 16].join("."));

    // Act
    let start = Instant::now();
    for i in 0..50usize {
        let sel = format!("{}.missing_{i}", vec!["a"; 24].join("."));
        let err = cached
            .extract_compact("bomb.json", Some(&sel), SliceKind::Value, false)
            .unwrap_err();
        assert!(matches!(
            err,
            ClaimLockError::TargetResolution {
                kind: IssueKind::Broken,
                ..
            }
        ));
    }
    let wide_err = wide_cached
        .extract_compact("wide.json", Some(&wide_sel), SliceKind::Value, false)
        .unwrap_err();
    let elapsed = start.elapsed();

    // Assert: bounded lookup fails closed quickly without exponential hang
    assert!(matches!(
        wide_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ref detail,
            ..
        } if detail.contains("exceeds maximum of") || detail.contains("not found")
    ));
    assert!(
        elapsed < Duration::from_millis(500),
        "50 dotted-key bomb queries took too long: {elapsed:?}"
    );
}

#[test]
fn test_predicate_field_lookup_isolates_yaml_sentinels_and_flags_yaml_string_vs_typed_ambiguity() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let json_f = dir.path().join("a.json");
    let toml_f = dir.path().join("a.toml");
    let yaml_f = dir.path().join("a.yaml");
    fs::write(
        &json_f,
        r#"{"items": [{"$yaml_number:1": "secret", "name": "wrong"}]}"#,
    )
    .unwrap();
    fs::write(
        &toml_f,
        "[[items]]\n\"$yaml_bool:true\" = \"yes\"\nname = \"hit\"\n",
    )
    .unwrap();
    fs::write(&yaml_f, "items:\n  - \"1\": foo\n    1: bar\n    name: x\n").unwrap();

    // Act
    let json_err = StructuredConfigExtractor::extract(
        &json_f,
        "a.json",
        Some(r#"items[1="secret"].name"#),
        SliceKind::Value,
    )
    .unwrap_err();
    let toml_err = StructuredConfigExtractor::extract(
        &toml_f,
        "a.toml",
        Some(r#"items[true="yes"].name"#),
        SliceKind::Value,
    )
    .unwrap_err();
    let yaml_eq_err = StructuredConfigExtractor::extract(
        &yaml_f,
        "a.yaml",
        Some(r#"items[1="foo"].name"#),
        SliceKind::Value,
    )
    .unwrap_err();
    let yaml_re_err = StructuredConfigExtractor::extract(
        &yaml_f,
        "a.yaml",
        Some(r#"items[1~="^f"].name"#),
        SliceKind::Value,
    )
    .unwrap_err();

    // Assert: JSON/TOML do NOT resolve internal `$yaml_*` sentinels; YAML fails AmbiguousTarget
    assert!(matches!(
        json_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ..
        }
    ));
    assert!(matches!(
        toml_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ..
        }
    ));
    assert!(matches!(
        yaml_eq_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::AmbiguousTarget,
            ..
        }
    ));
    assert!(matches!(
        yaml_re_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::AmbiguousTarget,
            ..
        }
    ));
}

#[test]
fn test_dotted_key_lookup_tries_longer_unambiguous_key_before_shorter_ambiguous_prefix() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let yaml_f = dir.path().join("dotted_ambig.yaml");
    fs::write(
        &yaml_f,
        concat!(
            "1.0: 100\n",
            "\"1.0\": 200\n",
            "\"1.0.sub\": 300\n",
            "1: 10\n",
            "\"1\": 20\n",
            "\"1.sub\": 30\n",
        ),
    )
    .unwrap();

    // Act
    let long_dotted = StructuredConfigExtractor::extract(
        &yaml_f,
        "dotted_ambig.yaml",
        Some("1.0.sub"),
        SliceKind::Value,
    )
    .unwrap();
    let short_dotted = StructuredConfigExtractor::extract(
        &yaml_f,
        "dotted_ambig.yaml",
        Some("1.sub"),
        SliceKind::Value,
    )
    .unwrap();
    let ambig_prefix = StructuredConfigExtractor::extract(
        &yaml_f,
        "dotted_ambig.yaml",
        Some("1.0"),
        SliceKind::Value,
    )
    .unwrap_err();

    // Assert
    assert_eq!(long_dotted.canonical, "300");
    assert_eq!(short_dotted.canonical, "30");
    assert!(matches!(
        ambig_prefix,
        ClaimLockError::TargetResolution {
            kind: IssueKind::AmbiguousTarget,
            ..
        }
    ));
}
