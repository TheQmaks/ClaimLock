use super::*;
use crate::extractors::languages::{
    LanguageId, build_cached_symbol_index, node_text, parse_source,
};

#[test]
fn test_node_locator_resolve_disambiguates_same_byte_range_and_rejects_mismatched_tree() {
    // Arrange: in Python, `foo` produces nested `module` -> `expression_statement` -> `identifier`
    // sharing the exact same byte range 0..3 with distinct tree-sitter node IDs.
    let tree = parse_source(LanguageId::Python, "foo").unwrap();
    let root = tree.root_node();
    let stmt = root.child(0).unwrap();
    let ident = stmt.child(0).unwrap();
    assert_eq!(root.byte_range(), 0..3);
    assert_eq!(stmt.byte_range(), 0..3);
    assert_eq!(ident.byte_range(), 0..3);
    assert_ne!(root.id(), stmt.id());
    assert_ne!(stmt.id(), ident.id());

    let root_loc = NodeLocator::from_node(root);
    let stmt_loc = NodeLocator::from_node(stmt);
    let ident_loc = NodeLocator::from_node(ident);

    let other_tree = parse_source(LanguageId::Python, "foo").unwrap();
    let out_of_range_loc = NodeLocator {
        start_byte: 50,
        end_byte: 60,
        node_id: ident.id(),
    };
    let bogus_id_loc = NodeLocator {
        start_byte: 0,
        end_byte: 3,
        node_id: usize::MAX,
    };

    // Act
    let resolved_ident = ident_loc.resolve(root).unwrap();
    let resolved_stmt = stmt_loc.resolve(root).unwrap();
    let resolved_root = root_loc.resolve(root).unwrap();
    let wrong_tree = ident_loc.resolve(other_tree.root_node());
    let out_of_range = out_of_range_loc.resolve(root);
    let bogus_id = bogus_id_loc.resolve(root);

    // Assert
    assert_eq!(resolved_ident.id(), ident.id());
    assert_eq!(resolved_ident.kind(), "identifier");
    assert_eq!(resolved_stmt.id(), stmt.id());
    assert_eq!(resolved_stmt.kind(), "expression_statement");
    assert_eq!(resolved_root.id(), root.id());
    assert_eq!(resolved_root.kind(), "module");
    assert!(wrong_tree.is_none());
    assert!(out_of_range.is_none());
    assert!(bogus_id.is_none());
}

#[test]
fn test_cached_symbol_match_resolve_and_failure_paths() {
    // Arrange: build matches covering prefix_nodes, inline_prefix_nodes, value_node, and go_iota_index
    let ts_src = concat!(
        "export class Svc {\n",
        "  @Guard('admin')\n",
        "  run(): void {}\n",
        "}\n",
        "export const LIMIT = 42;\n",
    );
    let ts_tree = parse_source(LanguageId::TypeScript, ts_src).unwrap();
    let ts_root = ts_tree.root_node();
    let ts_syms = build_cached_symbol_index(LanguageId::TypeScript, ts_root, ts_src.as_bytes());

    let run_sym = ts_syms.get("Svc.run").unwrap()[0].resolve(ts_root).unwrap();
    let limit_sym = ts_syms.get("LIMIT").unwrap()[0].resolve(ts_root).unwrap();
    let svc_cached = &ts_syms.get("Svc").unwrap()[0];
    let svc_sym = svc_cached.resolve(ts_root).unwrap();

    let go_src = "package p\nconst (\n    First = iota\n    Second\n)\n";
    let go_tree = parse_source(LanguageId::Go, go_src).unwrap();

    // Act
    let cached_full = CachedSymbolMatch::with_cached_prefixes(
        limit_sym.node,
        cache_nodes(&run_sym.prefix_nodes),
        cache_nodes(&limit_sym.inline_prefix_nodes),
        limit_sym.value_node,
    )
    .with_go_iota_index(Some(2));
    let resolved_full = cached_full.resolve(ts_root).unwrap();

    let resolved_no_val = svc_cached.resolve(ts_root).unwrap();

    let go_cached_index =
        build_cached_symbol_index(LanguageId::Go, go_tree.root_node(), go_src.as_bytes());
    let resolved_second = go_cached_index.get("Second").unwrap()[0]
        .resolve(go_tree.root_node())
        .unwrap();

    let other_ts_tree = parse_source(LanguageId::TypeScript, ts_src).unwrap();
    let bogus = NodeLocator {
        start_byte: 0,
        end_byte: 1,
        node_id: usize::MAX,
    };
    let mut bad_prefix = cached_full.clone();
    bad_prefix.prefix_nodes = Arc::from([bogus]);
    let mut bad_inline = cached_full.clone();
    bad_inline.inline_prefix_nodes = Arc::from([bogus]);
    let mut bad_val = cached_full.clone();
    bad_val.value_node = Some(bogus);

    // Assert
    assert_eq!(resolved_full.node.id(), limit_sym.node.id());
    assert_eq!(
        resolved_full
            .prefix_nodes
            .iter()
            .map(|n| node_text(*n, ts_src.as_bytes()))
            .collect::<Vec<_>>(),
        vec!["@Guard('admin')"]
    );
    assert_eq!(
        resolved_full
            .inline_prefix_nodes
            .iter()
            .map(|n| node_text(*n, ts_src.as_bytes()))
            .collect::<Vec<_>>(),
        vec!["export", "const"]
    );
    assert_eq!(
        node_text(resolved_full.value_node.unwrap(), ts_src.as_bytes()),
        "42"
    );
    assert_eq!(resolved_full.go_iota_index, Some(2));

    assert_eq!(resolved_no_val.node.id(), svc_sym.node.id());
    assert!(resolved_no_val.value_node.is_none());
    assert_eq!(resolved_no_val.go_iota_index, None);

    assert_eq!(resolved_second.go_iota_index, Some(1));
    assert_eq!(
        node_text(resolved_second.value_node.unwrap(), go_src.as_bytes()),
        "iota"
    );

    assert!(cached_full.resolve(other_ts_tree.root_node()).is_none());
    assert!(bad_prefix.resolve(ts_root).is_none());
    assert!(bad_inline.resolve(ts_root).is_none());
    assert!(bad_val.resolve(ts_root).is_none());
}

#[test]
fn test_cached_symbol_index_trie_lookup_keys_java_overloads_and_quoted_dots() {
    // Arrange
    let tree = parse_source(LanguageId::Python, "x = 1").unwrap();
    let root = tree.root_node();
    let entry = || CachedSymbolMatch::new(root, None);
    let mut index = CachedSymbolIndex::new();

    // Hierarchical Java qualified overload with dots inside `(...)`
    let a = index.enter(SymbolScopeId::ROOT, "A");
    index.push_at(a, entry());
    let b = index.enter(a, "B");
    index.push_at(b, entry());
    index.push(b, "m(java.util.List, java.sql.Date)", entry());
    index.push(b, "m(List,Date)", entry());

    // Exotic quoted key with dots inside a scope
    let enum_scope = index.enter(SymbolScopeId::ROOT, "Cfg");
    index.push_at(enum_scope, entry());
    index.push(enum_scope, "\"a.b\"", entry());
    index.push(enum_scope, "[obj.fn()]", entry());

    // Intermediate-only scope with no direct match
    let only_parent = index.enter(SymbolScopeId::ROOT, "OnlyParent");
    index.push(only_parent, "leaf", entry());

    // Long prefix shared across many members is stored once in the trie
    let long_prefix = "P".repeat(20_000);
    let long_scope = index.enter(SymbolScopeId::ROOT, &long_prefix);
    for i in 0..50 {
        index.push(long_scope, &format!("f{i}"), entry());
    }

    // Act
    let keys: Vec<&str> = index.keys().collect();
    let total_key_bytes: usize = keys.iter().map(|k| k.len()).sum();

    // Assert
    assert!(index.contains_key("A"));
    assert!(index.contains_key("A.B"));
    assert!(index.contains_key("A.B.m(java.util.List, java.sql.Date)"));
    assert!(index.contains_key("A.B.m(List,Date)"));
    assert!(!index.contains_key("A.B.m(java.util.List)"));
    assert!(index.contains_key("Cfg.\"a.b\""));
    assert!(index.contains_key("Cfg.[obj.fn()]"));
    assert!(!index.contains_key("OnlyParent"));
    assert!(index.contains_key("OnlyParent.leaf"));
    assert!(index.get("").is_none());
    assert!(index.contains_key(&format!("{long_prefix}.f0")));
    assert!(index.contains_key(&format!("{long_prefix}.f49")));
    assert!(keys.contains(&"A"));
    assert!(keys.contains(&"B"));
    assert!(keys.contains(&"m(java.util.List, java.sql.Date)"));
    assert_eq!(
        keys.iter().filter(|&&k| k == long_prefix.as_str()).count(),
        1
    );
    assert!(
        total_key_bytes < 25_000,
        "trie must store long prefix once; got {total_key_bytes} total key bytes"
    );
}
