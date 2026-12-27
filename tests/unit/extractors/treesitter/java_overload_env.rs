use super::{EnclosingTypeBinding, JavaOverloadScopeCache};
use crate::extractors::languages::{LanguageId, parse_source};
use crate::extractors::treesitter::ParsedSource;

#[test]
fn test_java_enclosing_type_scope_resolves_outer_mid_leaf_and_missing() {
    // Arrange
    let src = concat!(
        "package com.example;\n",
        "class Outer {\n",
        "    static class Date {}\n",
        "    static class Mid {\n",
        "        static class Leaf {}\n",
        "        void insideMid() {}\n",
        "    }\n",
        "    void insideOuter() {}\n",
        "}\n",
    );
    let parsed = ParsedSource::new(
        LanguageId::Java,
        src.to_owned(),
        parse_source(LanguageId::Java, src).unwrap(),
    );
    let root = parsed.root_node();
    let outer_m = parsed.symbol_index().get("Outer.insideOuter").unwrap()[0]
        .resolve_primary(root)
        .unwrap();
    let mid_m = parsed.symbol_index().get("Outer.Mid.insideMid").unwrap()[0]
        .resolve_primary(root)
        .unwrap();
    let mut cache = JavaOverloadScopeCache::default();
    let resolve = |cache: &mut JavaOverloadScopeCache, sym, name| match cache
        .scope_for(&parsed, sym)
        .resolve_head(name)
    {
        Some(EnclosingTypeBinding::Type(rel)) => Some(rel.clone()),
        Some(EnclosingTypeBinding::TypeParam) => Some("<tp>".to_owned()),
        None => None,
    };

    // Act & Assert
    assert_eq!(
        resolve(&mut cache, outer_m, "Date").as_deref(),
        Some("Outer.Date")
    );
    assert_eq!(
        resolve(&mut cache, outer_m, "Outer").as_deref(),
        Some("Outer")
    );
    assert_eq!(
        resolve(&mut cache, mid_m, "Leaf").as_deref(),
        Some("Outer.Mid.Leaf")
    );
    assert_eq!(
        resolve(&mut cache, mid_m, "Date").as_deref(),
        Some("Outer.Date")
    );
    assert_eq!(resolve(&mut cache, mid_m, "Missing"), None);
}
