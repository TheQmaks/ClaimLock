use super::{GoFileTypeIndex, GoResolvedTopKind};
use crate::extractors::languages::{LanguageId, parse_source};

#[test]
fn test_go_type_index_classifies_generic_specs_uses_and_double_ptrs() {
    // Arrange
    let src = concat!(
        "package p\n",
        "type S struct{ Field int }\n",
        "type Box[T any] []T\n",
        "type SBox = Box[S]\n",
        "type Ptr[T any] = *T\n",
        "type AliasPtr = *Ptr[S]\n",
        "type DoublePtr = **S\n",
        "type CycA CycB\n",
        "type CycB CycA\n",
    );
    let tree = parse_source(LanguageId::Go, src).unwrap();

    // Act
    let idx = GoFileTypeIndex::build(tree.root_node(), src.as_bytes());

    // Assert
    assert_eq!(
        idx.resolve_entry("S", 10, 0).map(|e| e.kind),
        Some(GoResolvedTopKind::Struct)
    );
    assert!(matches!(
        idx.resolve_entry("Box", 10, 1).map(|e| e.kind),
        Some(GoResolvedTopKind::GenericSpec(_))
    ));
    assert!(matches!(
        idx.resolve_entry("SBox", 10, 0).map(|e| e.kind),
        Some(GoResolvedTopKind::GenericUse(_))
    ));
    assert_eq!(
        idx.resolve_entry("AliasPtr", 10, 1).map(|e| e.ptrs),
        Some(1)
    );
    assert_eq!(
        idx.resolve_entry("DoublePtr", 10, 1).map(|e| e.kind),
        Some(GoResolvedTopKind::Other)
    );
    assert_eq!(
        idx.resolve_entry("CycA", 10, 1).map(|e| e.kind),
        Some(GoResolvedTopKind::Other)
    );
}

#[test]
fn test_go_type_index_skips_empty_blocks_and_non_generic_owners_and_sorts_block_specs() {
    // Arrange
    let src = concat!(
        "package p\n",
        "func empty_blocks() { { { _ = 1 } } }\n",
        "func plain(x int) int { return x }\n",
        "type NonGeneric struct{ X int }\n",
        "func has_local() {\n",
        "    type Local struct{ A int }\n",
        "    _ = Local{A: 1}\n",
        "    type Local []int\n",
        "    _ = Local{0}\n",
        "}\n",
        "func gen_fn[T any]() {}\n",
    );
    let tree = parse_source(LanguageId::Go, src).unwrap();
    let root = tree.root_node();

    // Act
    let idx = GoFileTypeIndex::build(root, src.as_bytes());
    let has_local_fn = root.named_child(4).unwrap();
    let has_local_body = has_local_fn.child_by_field_name("body").unwrap();
    let has_local_stmts = has_local_body.named_child(0).unwrap();
    let lit1 = src.find("_ = Local{A: 1}").unwrap();
    let lit2 = src.find("_ = Local{0}").unwrap();

    // Assert: only non-empty type-declaring scope and generic owner are indexed
    assert_eq!(idx.block_specs.len(), 1);
    assert_eq!(idx.owner_type_params.len(), 1);
    assert!(idx.owner_has_type_param(root.named_child(5).unwrap(), "T"));
    assert!(!idx.owner_has_type_param(root.named_child(2).unwrap(), "T"));
    assert!(matches!(
        idx.find_block_spec(has_local_stmts, "Local", 0),
        Ok(None)
    ));
    assert!(matches!(
        idx.find_block_spec(has_local_stmts, "Local", lit1),
        Ok(Some(_))
    ));
    assert!(matches!(
        idx.find_block_spec(has_local_stmts, "Local", lit2),
        Err(())
    ));

    // Cache saturation must return None (miss) for unseen keys, and FIFO-evict oldest entries
    // so newly encountered literals remain cached instead of thrashing.
    for i in 0..super::MAX_GO_LITERAL_CACHE_ENTRIES {
        idx.cache_literal_is_struct(i + 1_000_000, i % 2 == 0);
    }
    assert_eq!(idx.get_cached_literal_is_struct(usize::MAX), None);

    // Re-inserting an existing key updates in place without evicting oldest or growing `order`.
    idx.cache_literal_is_struct(1_000_001, false);
    assert_eq!(idx.get_cached_literal_is_struct(1_000_000), Some(true));

    // Inserting a new key evicts only the oldest (`1_000_000`) while caching the new key.
    idx.cache_literal_is_struct(999_999_999, true);
    assert_eq!(idx.get_cached_literal_is_struct(1_000_000), None);
    assert_eq!(idx.get_cached_literal_is_struct(1_000_001), Some(false));
    assert_eq!(idx.get_cached_literal_is_struct(999_999_999), Some(true));

    let guard = idx.literal_is_struct.lock().unwrap();
    assert_eq!(guard.map.len(), super::MAX_GO_LITERAL_CACHE_ENTRIES);
    assert_eq!(guard.order.len(), super::MAX_GO_LITERAL_CACHE_ENTRIES);
}
