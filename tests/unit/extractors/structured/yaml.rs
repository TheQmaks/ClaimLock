use super::*;
use crate::extractors::structured::extract_from_json;
use crate::models::SliceKind;

#[test]
fn test_yaml_preserves_128_bit_integers_and_typed_int128_keys() {
    // Arrange: 128-bit positive, negative, and map-key integers alongside unrelated key
    let yaml_a = concat!(
        "id: 12345678901234567890123\n",
        "neg: -12345678901234567890123\n",
        "str_id: \"12345678901234567890123\"\n",
        "other: 1\n",
        "by_id:\n",
        "  12345678901234567890123: hit\n",
    );
    let yaml_b = concat!(
        "id: 12345678901234567890124\n",
        "neg: -12345678901234567890123\n",
        "str_id: \"12345678901234567890123\"\n",
        "other: 1\n",
        "by_id:\n",
        "  12345678901234567890123: hit\n",
    );

    // Act
    let (root_a, _, has_typed_a) = parse_yaml_to_json(yaml_a, "a.yaml").unwrap();
    let (root_b, _, _) = parse_yaml_to_json(yaml_b, "b.yaml").unwrap();
    let id_a =
        extract_from_json(&root_a, "a.yaml#id", Some("id"), SliceKind::Value, false).unwrap();
    let id_b =
        extract_from_json(&root_b, "b.yaml#id", Some("id"), SliceKind::Value, false).unwrap();
    let neg_a =
        extract_from_json(&root_a, "a.yaml#neg", Some("neg"), SliceKind::Value, false).unwrap();
    let str_a = extract_from_json(
        &root_a,
        "a.yaml#str_id",
        Some("str_id"),
        SliceKind::Value,
        false,
    )
    .unwrap();
    let other_a = extract_from_json(
        &root_a,
        "a.yaml#other",
        Some("other"),
        SliceKind::Value,
        false,
    )
    .unwrap();
    let keyed = extract_from_json(
        &root_a,
        "a.yaml#by_id.12345678901234567890123",
        Some("by_id.12345678901234567890123"),
        SliceKind::Value,
        false,
    )
    .unwrap();

    // Assert
    assert!(has_typed_a);
    assert_eq!(id_a.canonical, "12345678901234567890123");
    assert_eq!(id_b.canonical, "12345678901234567890124");
    assert_ne!(id_a.sig, id_b.sig);
    assert_ne!(id_a.sig, str_a.sig);
    assert_eq!(neg_a.canonical, "-12345678901234567890123");
    assert_eq!(other_a.canonical, "1");
    assert_eq!(keyed.canonical, "\"hit\"");
}

#[test]
fn test_yaml_reports_has_typed_yaml_keys_false_for_string_only_mappings() {
    // Arrange & Act
    let (_, _, has_typed_plain) =
        parse_yaml_to_json("a: 1\nb:\n  c: true\n", "plain.yaml").unwrap();
    let (_, _, has_typed_num) = parse_yaml_to_json("1: one\n", "num.yaml").unwrap();

    // Assert
    assert!(!has_typed_plain);
    assert!(has_typed_num);
}

#[test]
fn test_yaml_nested_merge_keys_resolve_post_order_and_detect_drift() {
    // Arrange: base <- mid <- top merge chain (and precedence over later merge source `other`)
    let yaml_a = concat!(
        "base: &base { x: 1, y: 2 }\n",
        "mid: &mid { <<: *base, z: 3 }\n",
        "other: &other { x: 9 }\n",
        "top: { <<: [*mid, *other] }\n",
        "single: { <<: *mid }\n",
    );
    let yaml_b = yaml_a.replace("x: 1", "x: 7");

    // Act
    let (root_a, _, _) = parse_yaml_to_json(yaml_a, "a.yaml").unwrap();
    let (root_b, _, _) = parse_yaml_to_json(&yaml_b, "b.yaml").unwrap();
    let top_x_a = extract_from_json(
        &root_a,
        "a.yaml#top.x",
        Some("top.x"),
        SliceKind::Value,
        false,
    )
    .unwrap();
    let top_x_b = extract_from_json(
        &root_b,
        "b.yaml#top.x",
        Some("top.x"),
        SliceKind::Value,
        false,
    )
    .unwrap();
    let single_x = extract_from_json(
        &root_a,
        "a.yaml#single.x",
        Some("single.x"),
        SliceKind::Value,
        false,
    )
    .unwrap();

    // Assert: mid inherits base.x=1 before merging into top, beating other.x=9, and drift is caught
    assert_eq!(top_x_a.canonical, "1");
    assert_eq!(top_x_b.canonical, "7");
    assert_ne!(top_x_a.sig, top_x_b.sig);
    assert_eq!(single_x.canonical, "1");
}

#[test]
fn test_yaml_rejects_sentinel_collisions_duplicate_keys_overwide_ints_and_ambiguous_typed_keys() {
    use crate::models::IssueKind;

    // Arrange & Act: sentinel collisions, duplicate keys (including hex/dec alias), overwide >128-bit int
    for (label, doc) in [
        (
            "key sentinel",
            "error_pages:\n  404: /evil.html\n  \"$yaml_number:404\": /safe.html\n",
        ),
        (
            "tag sentinel",
            "v:\n  \"$yaml_tag\": \"!foo\"\n  \"$value\": bar\n",
        ),
        ("float sentinel", "v:\n  \"$float\": nan\n"),
        ("dup str key", "timeout: 30\ntimeout: 60\n"),
        ("dup int hex", "0x1F90: web\n8080: admin\n"),
        (
            "overwide int",
            "v: 100000000000000000000000000000000000000000\n",
        ),
    ] {
        let err = parse_yaml_to_json(doc, label).unwrap_err();
        assert!(
            matches!(
                err,
                ClaimLockError::TargetResolution {
                    kind: IssueKind::Broken,
                    ..
                }
            ),
            "expected Broken for {label}, got {err:?}"
        );
    }

    // Valid large float (`1e41`) and quoted big-int string remain accepted
    let (ok_root, _, _) = parse_yaml_to_json(
        "f: 1e41\ns: \"100000000000000000000000000000000000000000\"\n",
        "ok.yaml",
    )
    .unwrap();
    assert_eq!(
        extract_from_json(&ok_root, "ok.yaml#s", Some("s"), SliceKind::Value, false)
            .unwrap()
            .canonical,
        "\"100000000000000000000000000000000000000000\""
    );

    // String key + typed key with same text -> unquoted selector is AmbiguousTarget, quoted selects string key
    let (amb_root, _, _) = parse_yaml_to_json(
        "codes:\n  \"404\": /docs.html\n  404: /safe.html\n",
        "c.yaml",
    )
    .unwrap();
    let amb_err = extract_from_json(
        &amb_root,
        "c.yaml#codes.404",
        Some("codes.404"),
        SliceKind::Value,
        false,
    )
    .unwrap_err();
    let quoted_ok = extract_from_json(
        &amb_root,
        "c.yaml#codes[\"404\"]",
        Some("codes[\"404\"]"),
        SliceKind::Value,
        false,
    )
    .unwrap();
    assert!(matches!(
        amb_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::AmbiguousTarget,
            ..
        }
    ));
    assert_eq!(quoted_ok.canonical, "\"/docs.html\"");
}

#[test]
fn test_yaml_overwide_int_scanner_catches_anchors_explicit_keys_ls_and_allows_valid_strings_and_tags()
 {
    let big = "9999999999999999999999999999999999999991";
    // Reject: anchored, explicit key, U+2028 line separator after comment, negative > i128, custom tag
    for (label, doc) in [
        ("anchor.yaml", format!("x: &ref {big}\n")),
        ("explicit.yaml", format!("? {big}\n: ok\n")),
        ("ls.yaml", format!("# comment\u{2028}x: {big}\n")),
        (
            "neg.yaml",
            "x: &r -170141183460469231731687303715884105729\n".to_owned(),
        ),
        ("custom_tag.yaml", format!("x: !custom {big}\n")),
        ("empty_str_tag.yaml", format!("a: !!str\n{big}: ok\n")),
    ] {
        let err = parse_yaml_to_json(&doc, label).unwrap_err();
        assert!(
            matches!(
                err,
                ClaimLockError::TargetResolution {
                    kind: crate::models::IssueKind::Broken,
                    ref detail,
                    ..
                } if detail.contains("128-bit precision")
            ),
            "expected overwide int rejection for {label}, got {err:?}"
        );
    }

    // Accept: .inf paired with hex string, leading-zero string, >f64::MAX string, multiline plain,
    // next-line !!str, next-line block scalar, and explicit !!float.
    let huge_str = "9".repeat(310);
    let valid_doc = format!(
        concat!(
            "lim: .inf\n",
            "hash: 0x0123456789abcdef0123456789abcdef0123456789abcdef\n",
            "lead_zero: 0{big}\n",
            "over_f64: {huge_str}\n",
            "multiline: id is\n  {big}\n",
            "tagged_str: !!str\n  {big}\n",
            "block:\n  |\n  {big}\n",
            "explicit_float: !!float {big}\n",
        ),
        big = big,
        huge_str = huge_str,
    );
    let (root, _, _) = parse_yaml_to_json(&valid_doc, "valid.yaml").unwrap();
    assert_eq!(root["lead_zero"], format!("0{big}"));
    assert_eq!(root["over_f64"], huge_str);
    assert_eq!(root["tagged_str"], big);
}

#[test]
fn test_yaml_overwide_int_handles_non_specific_bang_tag_directives_and_block_mapping_tags() {
    let big = "1234567890123456789012345678901234567890";

    // Reject: bare `!`, `%TAG !! !custom:` rebound handle, and block-mapping tag leaking to key
    for (label, doc) in [
        ("bang.yaml", format!("x: ! {big}\n")),
        (
            "rebound_sec.yaml",
            format!("%TAG !! !custom:\n---\nx: !!str {big}\n"),
        ),
        ("block_map_tag.yaml", format!("a: !!str\n  {big}: 1\n")),
    ] {
        let err = parse_yaml_to_json(&doc, label).unwrap_err();
        assert!(
            matches!(
                err,
                ClaimLockError::TargetResolution {
                    kind: crate::models::IssueKind::Broken,
                    ref detail,
                    ..
                } if detail.contains("128-bit precision")
            ),
            "expected overwide int rejection for {label}, got {err:?}"
        );
    }

    // Accept: `%TAG !s! tag:yaml.org,2002:` and verbatim URI tag `!<urn:example:id>` alongside float
    let valid = format!(
        concat!(
            "%TAG !s! tag:yaml.org,2002:\n",
            "---\n",
            "a: 1.0e40\n",
            "b: !s!str {big}\n",
            "c: !<urn:example:id> {big}\n",
        ),
        big = big,
    );
    let (root, _, _) = parse_yaml_to_json(&valid, "tag_dir_valid.yaml").unwrap();
    assert_eq!(root["b"], big);
    assert_eq!(root["c"], big);
}

#[test]
fn test_yaml_overwide_int_rejects_trailing_whitespace_in_flow_and_block_scalars() {
    // Arrange: flow/block overwide ints followed by trailing blanks or indented EOF whitespace
    let big = "340282366920938463463374607431768211457";
    let cases = [
        (
            "flow_map_space.yaml",
            format!("limits: {{max_id: {big} }}\n"),
        ),
        ("flow_seq_space.yaml", format!("items: [{big} ]\n")),
        ("flow_seq_comma.yaml", format!("items: [{big} , 1]\n")),
        ("flow_seq_tab.yaml", format!("items: [{big}\t]\n")),
        ("flow_seq_nl.yaml", format!("items: [{big}\n]\n")),
        ("flow_key_space.yaml", format!("{{{big} : 1}}\n")),
        ("flow_explicit_tag.yaml", format!("{{? !foo {big} : 1}}\n")),
        ("block_eof_indent.yaml", format!("zz: {big}\n  ")),
    ];

    // Act & Assert
    for (label, doc) in cases {
        let err = parse_yaml_to_json(&doc, label).unwrap_err();
        assert!(
            matches!(
                err,
                ClaimLockError::TargetResolution {
                    kind: crate::models::IssueKind::Broken,
                    ref detail,
                    ..
                } if detail.contains("128-bit precision")
            ),
            "expected overwide int rejection for {label}, got {err:?}"
        );
    }
}

#[test]
fn test_yaml_quoted_and_str_tagged_merge_keys_stay_literal_and_mixed_fails_closed() {
    // Arrange: quoted `"<<": literal`, quoted `"<<": {admin: true}`, `!!str <<`, and valid merge + value `"<<"`
    let quoted_scalar = "raw:\n  \"<<\": literal\n  a: 1\n";
    let quoted_map = "cfg:\n  \"<<\": {admin: true}\n  user: bob\n";
    let single_quoted = "cfg:\n  '<<': {admin: true}\n";
    let escaped_quoted = "cfg:\n  \"\\x3c\\x3c\": {admin: true}\n";
    let str_tagged = "cfg:\n  !!str <<: literal\n";
    let bang_tagged = "cfg:\n  ! <<: literal\n";
    let block_key = "cfg:\n  ? |-\n    <<\n  : literal\n";
    let merge_with_quoted_val =
        "defaults: &d\n  retries: 3\nservice:\n  <<: *d\n  prev_icon: \"<<\"\n";
    let mixed = "defaults: &d\n  retries: 3\nservice:\n  <<: *d\nother:\n  \"<<\": literal\n";

    // Act
    let (r_scalar, _, _) = parse_yaml_to_json(quoted_scalar, "q1.yaml").unwrap();
    let (r_map, _, _) = parse_yaml_to_json(quoted_map, "q2.yaml").unwrap();
    let (r_sgl, _, _) = parse_yaml_to_json(single_quoted, "q3.yaml").unwrap();
    let (r_esc, _, _) = parse_yaml_to_json(escaped_quoted, "q4.yaml").unwrap();
    let (r_str, _, _) = parse_yaml_to_json(str_tagged, "q5.yaml").unwrap();
    let (r_bang, _, _) = parse_yaml_to_json(bang_tagged, "q6.yaml").unwrap();
    let (r_blk, _, _) = parse_yaml_to_json(block_key, "q7.yaml").unwrap();
    let (r_val, _, _) = parse_yaml_to_json(merge_with_quoted_val, "val.yaml").unwrap();
    let mixed_err = parse_yaml_to_json(mixed, "mixed.yaml").unwrap_err();

    // Assert
    assert_eq!(r_scalar["raw"]["<<"], "literal");
    assert_eq!(r_scalar["raw"]["a"], 1);
    assert_eq!(r_map["cfg"]["<<"]["admin"], true);
    assert!(r_map["cfg"].get("admin").is_none());
    assert_eq!(r_sgl["cfg"]["<<"]["admin"], true);
    assert_eq!(r_esc["cfg"]["<<"]["admin"], true);
    assert_eq!(r_str["cfg"]["<<"], "literal");
    assert_eq!(
        r_bang["cfg"],
        serde_json::json!({"$yaml_complex:{\"$value\":\"<<\",\"$yaml_tag\":\"!!\"}": "literal"})
    );
    assert_eq!(r_blk["cfg"]["<<"], "literal");
    assert_eq!(r_val["service"]["retries"], 3);
    assert_eq!(r_val["service"]["prev_icon"], "<<");
    assert!(matches!(
        mixed_err,
        ClaimLockError::TargetResolution {
            kind: crate::models::IssueKind::Broken,
            ref detail,
            ..
        } if detail.contains("mixes plain '<<'")
    ));
}

#[test]
fn test_yaml_merges_inside_complex_mapping_keys_and_rejects_post_merge_duplicates() {
    // Arrange (Pass 35 #15)
    let v1 = "base: &b\n  k: 1\nm:\n  ? { <<: *b }\n  : val\n";
    let v2 = "base: &b\n  k: 2\nm:\n  ? { <<: *b }\n  : val\n";
    let dup = "base: &b\n  k: 1\nm:\n  ? { <<: *b }\n  : 1\n  ? { k: 1 }\n  : 2\n";

    // Act
    let (j1, _, _) = parse_yaml_to_json(v1, "k1.yaml").unwrap();
    let (j2, _, _) = parse_yaml_to_json(v2, "k2.yaml").unwrap();
    let dup_err = parse_yaml_to_json(dup, "dup.yaml").unwrap_err();

    // Assert: complex key merges *b cleanly, drifts when *b mutates, and rejects post-merge duplicate
    assert_eq!(
        j1["m"],
        serde_json::json!({"$yaml_complex:{\"k\":1}": "val"})
    );
    assert_ne!(j1["m"], j2["m"]);
    assert!(matches!(
        dup_err,
        ClaimLockError::TargetResolution {
            kind: crate::models::IssueKind::Broken,
            ref detail,
            ..
        } if detail.contains("duplicate")
    ));
}
