use std::fs;

use tempfile::TempDir;

use crate::extractors::structured::tests::StructuredConfigExtractor;
use crate::models::SliceKind;

#[test]
fn test_dotenv_backslash_unescaping_and_inline_comments_after_quotes() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let env_f = dir.path().join(".env");
    fs::write(
        &env_f,
        "WIN_PATH=\"C:\\\\new\\\\readme\"\nQUOTED=\"hello # world\" # trailing comment\nSINGLE='keep \\\\ raw' # trailing\nUNQUOTED=abc\t# tab comment\n",
    )
    .unwrap();

    // Act
    let win =
        StructuredConfigExtractor::extract(&env_f, ".env", Some("WIN_PATH"), SliceKind::Value)
            .unwrap();
    let quoted =
        StructuredConfigExtractor::extract(&env_f, ".env", Some("QUOTED"), SliceKind::Value)
            .unwrap();
    let single =
        StructuredConfigExtractor::extract(&env_f, ".env", Some("SINGLE"), SliceKind::Value)
            .unwrap();
    let unquoted =
        StructuredConfigExtractor::extract(&env_f, ".env", Some("UNQUOTED"), SliceKind::Value)
            .unwrap();

    // Assert
    assert_eq!(win.canonical, "\"C:\\\\new\\\\readme\"");
    assert_eq!(quoted.canonical, "\"hello # world\"");
    assert_eq!(single.canonical, "\"keep \\\\\\\\ raw\"");
    assert_eq!(unquoted.canonical, "\"abc\"");
}

#[test]
fn test_dotenv_multiline_quotes_tab_export_empty_comment_and_body_collision_resistance() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let env_a = dir.path().join(".env.a");
    let env_b = dir.path().join(".env.b");
    let env_multi = dir.path().join(".env.multi");

    fs::write(&env_a, "A=\"1\nB=2\"\n").unwrap();
    fs::write(&env_b, "A=1\nB=2\n").unwrap();
    fs::write(
        &env_multi,
        "export\tKEY=val\nEMPTY= # comment only\nCERT=\"line1\nline2\" # trailing\nRAW='raw1\nraw2'\n",
    )
    .unwrap();

    // Act
    let body_a =
        StructuredConfigExtractor::extract(&env_a, ".env.a", None, SliceKind::Body).unwrap();
    let body_b =
        StructuredConfigExtractor::extract(&env_b, ".env.b", None, SliceKind::Body).unwrap();
    let key_v =
        StructuredConfigExtractor::extract(&env_multi, ".env.multi", Some("KEY"), SliceKind::Value)
            .unwrap();
    let empty_v = StructuredConfigExtractor::extract(
        &env_multi,
        ".env.multi",
        Some("EMPTY"),
        SliceKind::Value,
    )
    .unwrap();
    let cert_v = StructuredConfigExtractor::extract(
        &env_multi,
        ".env.multi",
        Some("CERT"),
        SliceKind::Value,
    )
    .unwrap();
    let raw_v =
        StructuredConfigExtractor::extract(&env_multi, ".env.multi", Some("RAW"), SliceKind::Value)
            .unwrap();

    // Assert
    assert_ne!(body_a.sig, body_b.sig);
    assert_eq!(key_v.canonical, "\"val\"");
    assert_eq!(empty_v.canonical, "\"\"");
    assert_eq!(cert_v.canonical, "\"line1\\nline2\"");
    assert_eq!(raw_v.canonical, "\"raw1\\nraw2\"");
}

#[test]
fn test_dotenv_preserves_unquoted_leading_hash_values() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let env_f = dir.path().join(".env");
    fs::write(
        &env_f,
        "BRAND_COLOR=#ff0000\nACCENT=#00ff00 # inline comment\nEMPTY= # comment only\n",
    )
    .unwrap();

    // Act
    let brand =
        StructuredConfigExtractor::extract(&env_f, ".env", Some("BRAND_COLOR"), SliceKind::Value)
            .unwrap();
    let accent =
        StructuredConfigExtractor::extract(&env_f, ".env", Some("ACCENT"), SliceKind::Value)
            .unwrap();
    let empty = StructuredConfigExtractor::extract(&env_f, ".env", Some("EMPTY"), SliceKind::Value)
        .unwrap();

    // Assert
    assert_eq!(brand.canonical, "\"#ff0000\"");
    assert_eq!(accent.canonical, "\"#00ff00\"");
    assert_eq!(empty.canonical, "\"\"");
}

#[test]
fn test_dotenv_quoted_tail_validation_handles_trailing_garbage_and_eof() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let env_f = dir.path().join(".env");
    fs::write(
        &env_f,
        "BAD_DBL=\"abc\"extra\nBAD_SGL='abc'extra\nEOF_SGL='last'",
    )
    .unwrap();

    // Act
    let bad_dbl =
        StructuredConfigExtractor::extract(&env_f, ".env", Some("BAD_DBL"), SliceKind::Value)
            .unwrap();
    let bad_sgl =
        StructuredConfigExtractor::extract(&env_f, ".env", Some("BAD_SGL"), SliceKind::Value)
            .unwrap();
    let eof_sgl =
        StructuredConfigExtractor::extract(&env_f, ".env", Some("EOF_SGL"), SliceKind::Value)
            .unwrap();

    // Assert
    assert_eq!(bad_dbl.canonical, "\"\\\"abc\\\"extra\"");
    assert_eq!(bad_sgl.canonical, "\"'abc'extra\"");
    assert_eq!(eof_sgl.canonical, "\"last\"");
}

#[test]
fn test_dotenv_strips_leading_utf8_bom() {
    // Arrange & Act
    let plain = super::parse_dotenv("\u{FEFF}K=1\nOTHER=2\n");
    let exported = super::parse_dotenv("\u{FEFF}export K=val\n");
    let commented = super::parse_dotenv("\u{FEFF}# leading comment\nK=3\n");

    // Assert
    assert_eq!(plain.get("K").map(String::as_str), Some("1"));
    assert_eq!(plain.get("OTHER").map(String::as_str), Some("2"));
    assert_eq!(exported.get("K").map(String::as_str), Some("val"));
    assert_eq!(commented.get("K").map(String::as_str), Some("3"));
}

#[test]
fn test_dotenv_enforces_structured_node_and_byte_budgets() {
    // Arrange: 100,001 entries exceeds MAX_STRUCTURED_NODES = 100,000
    use std::fmt::Write as _;
    let mut over_nodes = String::with_capacity(1_100_000);
    for i in 0..=100_000usize {
        writeln!(over_nodes, "K{i}=").unwrap();
    }

    // Act
    let err = super::parse_dotenv_bounded(&over_nodes, ".env").unwrap_err();

    // Assert
    assert!(
        matches!(
            err,
            crate::errors::ClaimLockError::TargetResolution {
                kind: crate::models::IssueKind::Broken,
                ref detail,
                ..
            } if detail.contains("maximum node count")
        ),
        "expected Broken node limit error, got {err:?}"
    );
}
