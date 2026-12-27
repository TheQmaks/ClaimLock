use super::super::{LanguageId, MAX_IMPORT_EXPANSIONS, parse_source};
use super::extract_rust_scope_imports;

#[test]
fn test_rust_scope_imports_retains_multi_namespace_bindings_without_overwriting() {
    // Arrange (Pass 41 #1)
    let src = concat!(
        "extern crate core as x;\n",
        "use ext_t::MyType as x;\n",
        "use ext_v::my_fn as x;\n",
        "use ext_t::MyType as x;\n",
        "use x::mem::drop as x;\n",
    );
    let tree = parse_source(LanguageId::Rust, src).unwrap();

    // Act
    let scope = extract_rust_scope_imports(tree.root_node(), src.as_bytes());

    // Assert: first use preserved in `map`, additional distinct uses retained in `extra_uses`,
    // duplicates skipped, and `extern crate` stays separate in `externs`.
    assert!(!scope.exhausted);
    assert_eq!(scope.externs.get("x").map(String::as_str), Some("core"));
    assert_eq!(
        scope.map.get("x").map(String::as_str),
        Some("ext_t::MyType")
    );
    assert_eq!(
        scope.extra_uses.get("x").map(Vec::as_slice),
        Some(&["ext_v::my_fn".to_owned(), "x::mem::drop".to_owned()][..])
    );
}

#[test]
fn test_rust_scope_imports_multi_use_enforces_import_budget() {
    // Arrange (Pass 41 #1): excessive colliding `use ... as x` bindings must hit ImportBudget
    use std::fmt::Write as _;

    let mut src = String::new();
    for i in 0..(MAX_IMPORT_EXPANSIONS + 50) {
        writeln!(src, "use p{i}::item as x;").unwrap();
    }
    let tree = parse_source(LanguageId::Rust, &src).unwrap();

    // Act
    let scope = extract_rust_scope_imports(tree.root_node(), src.as_bytes());

    // Assert
    assert!(scope.exhausted);
    assert!(scope.all.len() <= MAX_IMPORT_EXPANSIONS);
}
