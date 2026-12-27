use super::*;
use crate::extractors::languages::{LanguageId, parse_source};

#[test]
fn test_extract_java_package() {
    // Arrange
    let src = "package com.example;\nclass Outer {}\n";
    let parsed = ParsedSource::new(
        LanguageId::Java,
        src.to_owned(),
        parse_source(LanguageId::Java, src).unwrap(),
    );

    // Act & Assert
    assert_eq!(
        extract_java_package(parsed.root_node(), parsed.source_bytes()),
        (Some("com.example".to_owned()), false)
    );
}
