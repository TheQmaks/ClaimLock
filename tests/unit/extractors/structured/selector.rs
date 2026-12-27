use super::*;

#[test]
fn test_selector_parser_handles_keys_indices_predicates_and_bounds() {
    // Arrange & Act
    let parsed = parse_key_path(r#"jobs[0]["a.b"][id="c"][k~="^v\\d+"][~="^ok$"]"#).unwrap();
    let over_bytes = "a".repeat(MAX_SELECTOR_BYTES + 1);
    let over_segs = vec!["a"; MAX_KEY_PATH_SEGMENTS + 1].join(".");
    let over_regex = format!("items{}", r#"[~="a"]"#.repeat(MAX_REGEX_PREDICATES + 1));

    // Assert
    assert_eq!(
        parsed,
        vec![
            KeySegment::Key("jobs".into()),
            KeySegment::Index(0),
            KeySegment::QuotedKey("a.b".into()),
            KeySegment::PredicateEq {
                key: "id".into(),
                value: "c".into(),
            },
            KeySegment::PredicateKeyRegex {
                key: "k".into(),
                pattern: r"^v\d+".into(),
            },
            KeySegment::PredicateRegex("^ok$".into()),
        ]
    );
    assert!(
        parse_key_path(&over_bytes)
            .unwrap_err()
            .contains("maximum of 4096 bytes")
    );
    assert!(
        parse_key_path(&over_segs)
            .unwrap_err()
            .contains("maximum of 256 segments")
    );
    assert!(
        parse_key_path(&over_regex)
            .unwrap_err()
            .contains("maximum of 16 regex predicates")
    );
}
