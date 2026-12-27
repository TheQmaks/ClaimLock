use serde_json::{Value, json};

use super::*;

#[test]
fn test_confirm_entry_serde_skips_none_diff_and_includes_some_diff() {
    // Arrange
    let key = BindingKey {
        source: "docs/guide.md".to_owned(),
        target: "src/app.py#TOPIC".to_owned(),
        slice: SliceKind::Value,
        id: "primary".to_owned(),
    };
    let without_diff = ConfirmEntry {
        key: key.clone(),
        claim_text: "Topic is v1.".to_owned(),
        diff: None,
    };
    let with_diff = ConfirmEntry {
        key,
        claim_text: "Topic is v1.".to_owned(),
        diff: Some("-'v1'\n+'v2'\n".to_owned()),
    };
    let expected_without = json!({
        "key": {
            "source": "docs/guide.md",
            "target": "src/app.py#TOPIC",
            "slice": "value",
            "id": "primary"
        },
        "claim_text": "Topic is v1."
    });
    let expected_with = json!({
        "key": {
            "source": "docs/guide.md",
            "target": "src/app.py#TOPIC",
            "slice": "value",
            "id": "primary"
        },
        "claim_text": "Topic is v1.",
        "diff": "-'v1'\n+'v2'\n"
    });

    // Act
    let val_without = serde_json::to_value(&without_diff).unwrap();
    let val_with = serde_json::to_value(&with_diff).unwrap();
    let roundtrip_without: ConfirmEntry = serde_json::from_value(val_without.clone()).unwrap();
    let roundtrip_with: ConfirmEntry = serde_json::from_value(val_with.clone()).unwrap();

    // Assert
    assert_eq!(val_without, expected_without);
    assert_eq!(val_with, expected_with);
    assert_eq!(roundtrip_without, without_diff);
    assert_eq!(roundtrip_with, with_diff);
}

#[test]
fn test_status_entry_serde_skips_absent_optional_fields_and_includes_present_fields() {
    // Arrange
    let minimal = StatusEntry {
        source: "docs/orphan.md".to_owned(),
        line: None,
        target: "src/old.py".to_owned(),
        slice: None,
        status: BindingStatus::Orphan,
        claim_text: String::new(),
        id: String::new(),
    };
    let full = StatusEntry {
        source: "docs/guide.md".to_owned(),
        line: Some(14),
        target: "src/app.rs#run".to_owned(),
        slice: Some(SliceKind::Signature),
        status: BindingStatus::Ok,
        claim_text: "Runs app.".to_owned(),
        id: "primary".to_owned(),
    };
    let expected_minimal = json!({
        "source": "docs/orphan.md",
        "target": "src/old.py",
        "status": "ORPHAN",
        "claim_text": ""
    });
    let expected_full = json!({
        "source": "docs/guide.md",
        "line": 14,
        "target": "src/app.rs#run",
        "slice": "signature",
        "status": "OK",
        "claim_text": "Runs app.",
        "id": "primary"
    });

    // Act
    let val_minimal = serde_json::to_value(&minimal).unwrap();
    let val_full = serde_json::to_value(&full).unwrap();
    let roundtrip_minimal: StatusEntry = serde_json::from_value(val_minimal.clone()).unwrap();
    let roundtrip_full: StatusEntry = serde_json::from_value(val_full.clone()).unwrap();

    // Assert
    assert_eq!(val_minimal, expected_minimal);
    assert_eq!(val_full, expected_full);
    assert_eq!(roundtrip_minimal, minimal);
    assert_eq!(roundtrip_full, full);
}

#[test]
fn test_init_action_serializes_lowercase_and_rejects_capitalized_input() {
    // Arrange
    let report = InitReport {
        entries: vec![
            InitEntry {
                path: ".claimlock.toml".to_owned(),
                action: InitAction::Created,
            },
            InitEntry {
                path: "claimlock.lock".to_owned(),
                action: InitAction::Kept,
            },
        ],
    };
    let expected_report = json!({
        "entries": [
            { "path": ".claimlock.toml", "action": "created" },
            { "path": "claimlock.lock", "action": "kept" }
        ]
    });

    // Act
    let created_json = serde_json::to_string(&InitAction::Created).unwrap();
    let kept_json = serde_json::to_string(&InitAction::Kept).unwrap();
    let report_val: Value = serde_json::to_value(&report).unwrap();
    let roundtrip: InitReport = serde_json::from_value(report_val.clone()).unwrap();
    let invalid_upper = serde_json::from_str::<InitAction>("\"Created\"");

    // Assert
    assert_eq!(created_json, "\"created\"");
    assert_eq!(kept_json, "\"kept\"");
    assert_eq!(report_val, expected_report);
    assert_eq!(roundtrip, report);
    assert!(invalid_upper.is_err());
}
