use super::*;

#[test]
fn test_slice_kind_from_str_parses_all_variants_and_rejects_unknown() {
    // Arrange
    let pairs = [
        ("exists", SliceKind::Exists),
        ("signature", SliceKind::Signature),
        ("value", SliceKind::Value),
        ("deps", SliceKind::Deps),
        ("body", SliceKind::Body),
    ];

    // Act & Assert
    for (raw, expected) in pairs {
        assert_eq!(raw.parse::<SliceKind>(), Ok(expected));
    }
    assert!("unknown".parse::<SliceKind>().is_err());
}

#[test]
fn test_directive_target_and_key_with_and_without_selector() {
    // Arrange
    let with_sel = Directive {
        source: "docs/features.md".into(),
        line: 14,
        target_path: "handler/messages.py".into(),
        resolved_target_path: None,
        symlink_hops: Vec::new(),
        selector: Some("process_message".into()),
        slice: SliceKind::Deps,
        id: "primary".into(),
        claim_text: "Uses SQS.".into(),
        raw_target: "handler/messages.py#process_message".into(),
    };
    let without_sel = Directive {
        source: "README.md".into(),
        line: 3,
        target_path: "Dockerfile".into(),
        resolved_target_path: None,
        symlink_hops: Vec::new(),
        selector: None,
        slice: SliceKind::Exists,
        id: String::new(),
        claim_text: "Has Dockerfile.".into(),
        raw_target: "Dockerfile".into(),
    };
    let expected_key = BindingKey {
        source: "docs/features.md".into(),
        target: "handler/messages.py#process_message".into(),
        slice: SliceKind::Deps,
        id: "primary".into(),
    };

    // Act
    let target_a = with_sel.target();
    let target_b = without_sel.target();
    let key_a = with_sel.key();

    // Assert
    assert_eq!(target_a, "handler/messages.py#process_message");
    assert_eq!(target_b, "Dockerfile");
    assert_eq!(key_a, expected_key);
}

#[test]
fn test_binding_key_lexicographic_ordering() {
    // Arrange
    let k1 = BindingKey {
        source: "a.md".into(),
        target: "src/b.py".into(),
        slice: SliceKind::Body,
        id: String::new(),
    };
    let k2 = BindingKey {
        source: "a.md".into(),
        target: "src/b.py".into(),
        slice: SliceKind::Deps,
        id: String::new(),
    };
    let k3 = BindingKey {
        source: "b.md".into(),
        target: "src/a.py".into(),
        slice: SliceKind::Body,
        id: String::new(),
    };
    let mut keys = vec![k3.clone(), k2.clone(), k1.clone()];

    // Act
    keys.sort();

    // Assert
    assert_eq!(keys, vec![k1, k2, k3]);
}

#[test]
fn test_scan_config_default_exclude_and_explicit_empty_override() {
    // Arrange
    let expected_defaults = vec![
        "**/*.min.js".to_owned(),
        "**/*.min.css".to_owned(),
        "**/*.bundle.js".to_owned(),
    ];

    // Act
    let default_cfg = Config::default();
    let empty_doc: Config = toml::from_str("").unwrap();
    let omitted_exclude: Config = toml::from_str("[scan]\nrespect_gitignore = false\n").unwrap();
    let explicit_empty: Config = toml::from_str("[scan]\nexclude = []\n").unwrap();

    // Assert
    assert_eq!(default_cfg.scan.exclude, expected_defaults);
    assert_eq!(empty_doc.scan.exclude, expected_defaults);
    assert_eq!(omitted_exclude.scan.exclude, expected_defaults);
    assert_eq!(explicit_empty.scan.exclude, Vec::<String>::new());
}

#[test]
fn test_binding_key_serde_omits_empty_id_and_defaults_on_deserialize() {
    // Arrange
    let without_id = BindingKey {
        source: "docs/spec.md".to_owned(),
        target: "src/app.rs#run".to_owned(),
        slice: SliceKind::Signature,
        id: String::new(),
    };
    let with_id = BindingKey {
        source: "docs/spec.md".to_owned(),
        target: "src/app.rs#run".to_owned(),
        slice: SliceKind::Signature,
        id: "primary".to_owned(),
    };

    // Act
    let without_val = serde_json::to_value(&without_id).unwrap();
    let roundtrip_without: BindingKey = serde_json::from_value(without_val.clone()).unwrap();
    let with_val = serde_json::to_value(&with_id).unwrap();
    let roundtrip_with: BindingKey = serde_json::from_value(with_val.clone()).unwrap();

    // Assert
    assert_eq!(
        without_val,
        serde_json::json!({
            "source": "docs/spec.md",
            "target": "src/app.rs#run",
            "slice": "signature",
        })
    );
    assert_eq!(roundtrip_without, without_id);
    assert_eq!(
        with_val,
        serde_json::json!({
            "source": "docs/spec.md",
            "target": "src/app.rs#run",
            "slice": "signature",
            "id": "primary",
        })
    );
    assert_eq!(roundtrip_with, with_id);
}

#[test]
fn test_format_target_quotes_leading_and_trailing_whitespace_paths() {
    assert_eq!(format_target(" a.txt", None), "\" a.txt\"");
    assert_eq!(format_target(" a.txt", Some("sec")), "\" a.txt\"#sec");
    assert_eq!(format_target("a.txt ", None), "\"a.txt \"");
    assert_eq!(
        format_target("dir with space/a.txt", None),
        "dir with space/a.txt"
    );
}
