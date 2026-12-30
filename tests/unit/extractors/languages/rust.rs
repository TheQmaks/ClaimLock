use std::fmt::Write;
use std::time::Instant;

use super::super::{
    LanguageId, build_cached_symbol_index, extract_imports, extract_imports_checked, parse_source,
};

#[test]
fn test_rust_indexes_trait_members_and_inline_modules() {
    // Arrange
    let src = concat!(
        "mod external_only;\n",
        "pub trait Broker {\n",
        "    const VERSION: u32 = 1;\n",
        "    fn send(&self, payload: &[u8]);\n",
        "    fn flush(&self) {}\n",
        "}\n",
        "pub mod internal {\n",
        "    pub struct Client;\n",
        "    impl Client {\n",
        "        pub fn connect() {}\n",
        "    }\n",
        "}\n",
    );
    let tree = parse_source(LanguageId::Rust, src).unwrap();

    // Act
    let symbols = build_cached_symbol_index(LanguageId::Rust, tree.root_node(), src.as_bytes());

    // Assert
    assert!(!symbols.contains_key("external_only"));
    assert!(symbols.contains_key("Broker"));
    assert!(symbols.contains_key("Broker.VERSION"));
    assert!(
        symbols.get("Broker.VERSION").unwrap()[0]
            .resolve(tree.root_node())
            .unwrap()
            .value_node
            .is_some()
    );
    assert!(symbols.contains_key("Broker.send"));
    assert!(symbols.contains_key("Broker.flush"));
    assert!(symbols.contains_key("internal"));
    assert!(symbols.contains_key("internal.Client"));
    assert!(symbols.contains_key("internal.Client.connect"));
}

#[test]
fn test_rust_extracts_nested_use_trees_aliases_and_wildcards() {
    // Arrange
    let src = concat!(
        "use std::collections::{BTreeMap as Map, HashSet};\n",
        "use std::fmt::{self, Display};\n",
        "use tracing::prelude::*;\n",
    );
    let tree = parse_source(LanguageId::Rust, src).unwrap();

    // Act
    let (map, all) = extract_imports(LanguageId::Rust, tree.root_node(), src.as_bytes());

    // Assert
    assert_eq!(
        map.get("Map").map(String::as_str),
        Some("std::collections::BTreeMap")
    );
    assert_eq!(
        map.get("HashSet").map(String::as_str),
        Some("std::collections::HashSet")
    );
    assert_eq!(map.get("fmt").map(String::as_str), Some("std::fmt"));
    assert_eq!(
        map.get("Display").map(String::as_str),
        Some("std::fmt::Display")
    );
    assert!(all.contains("tracing::prelude::*"));
}

#[test]
fn test_rust_indexes_trait_associated_type_and_caps_deep_inline_modules() {
    // Arrange
    let trait_src =
        "pub trait Codec {\n    type Output;\n    fn decode(&self) -> Self::Output;\n}\n";
    let trait_tree = parse_source(LanguageId::Rust, trait_src).unwrap();
    let deep_src = format!(
        "{}fn leaf() {{}}{}",
        "mod m { ".repeat(120),
        " }".repeat(120)
    );
    let deep_tree = parse_source(LanguageId::Rust, &deep_src).unwrap();

    // Act
    let trait_syms = build_cached_symbol_index(
        LanguageId::Rust,
        trait_tree.root_node(),
        trait_src.as_bytes(),
    );
    let deep_syms =
        build_cached_symbol_index(LanguageId::Rust, deep_tree.root_node(), deep_src.as_bytes());

    // Assert
    assert!(trait_syms.contains_key("Codec.Output"));
    assert!(
        trait_syms.get("Codec.Output").unwrap()[0]
            .resolve(trait_tree.root_node())
            .unwrap()
            .value_node
            .is_none()
    );
    assert!(deep_syms.contains_key("m"));
    assert!(deep_syms.len() <= super::MAX_SYMBOL_NESTING_DEPTH + 2);
}

fn total_import_bytes(
    map: &std::collections::BTreeMap<String, String>,
    all: &std::collections::BTreeSet<String>,
) -> usize {
    let map_bytes: usize = map.iter().map(|(k, v)| k.len() + v.len()).sum();
    let all_bytes: usize = all.iter().map(String::len).sum();
    map_bytes + all_bytes
}

#[test]
fn test_rust_use_tree_bounds_nested_amplification_and_preserves_normal_imports() {
    // Arrange:
    // 1. Depth-500 nested amplification attack (`use a::{a::{...{x0..x499}}};`) plus normal nested `use`.
    let leaves = (0..500)
        .map(|i| format!("x{i}"))
        .collect::<Vec<_>>()
        .join(", ");
    let depth_bomb_src = format!(
        "use {open}{leaves}{close};\nuse crate::net::{{tls::{{self as tls_mod, Config, *}}, client as _}};\n",
        open = "a::{".repeat(500),
        close = "}".repeat(500),
    );
    let depth_tree = parse_source(LanguageId::Rust, &depth_bomb_src).unwrap();
    let normal_src = "use crate::net::{tls::{self as tls_mod, Config, *}, client as _};\n";
    let normal_tree = parse_source(LanguageId::Rust, normal_src).unwrap();

    // 2. Within-depth byte-budget amplification attack (depth 20, long segments, 300 leaves).
    let long_seg = "s".repeat(200);
    let byte_leaves = (0..300)
        .map(|i| format!("leaf_{i}"))
        .collect::<Vec<_>>()
        .join(", ");
    let byte_bomb_src = format!(
        "use {open}{byte_leaves}{close};\n",
        open = format!("{long_seg}::{{").repeat(20),
        close = "}".repeat(20),
    );
    let byte_tree = parse_source(LanguageId::Rust, &byte_bomb_src).unwrap();

    // 3. File-wide expansion cap across multiple separate `use` declarations (100 * 60 = 6,000).
    let mut multi_use_src = String::new();
    for group in 0..100 {
        let items = (0..60)
            .map(|item| format!("i_{group}_{item}"))
            .collect::<Vec<_>>()
            .join(", ");
        writeln!(multi_use_src, "use m{group}::{{{items}}};").unwrap();
    }
    let multi_tree = parse_source(LanguageId::Rust, &multi_use_src).unwrap();

    // Act
    let (depth_map, depth_all, depth_exhausted) = extract_imports_checked(
        LanguageId::Rust,
        depth_tree.root_node(),
        depth_bomb_src.as_bytes(),
    );
    let (normal_map, normal_all, normal_exhausted) = extract_imports_checked(
        LanguageId::Rust,
        normal_tree.root_node(),
        normal_src.as_bytes(),
    );
    let (byte_map, byte_all, byte_exhausted) = extract_imports_checked(
        LanguageId::Rust,
        byte_tree.root_node(),
        byte_bomb_src.as_bytes(),
    );
    let (multi_map, multi_all, multi_exhausted) = extract_imports_checked(
        LanguageId::Rust,
        multi_tree.root_node(),
        multi_use_src.as_bytes(),
    );

    // Assert: depth-500 bomb fails closed (exhausted=true) while normal nested `use` resolves.
    assert!(depth_exhausted);
    assert!(depth_all.len() <= super::MAX_RUST_USE_EXPANSIONS);
    assert!(total_import_bytes(&depth_map, &depth_all) <= super::MAX_RUST_USE_BYTES);
    assert!(!depth_map.contains_key("x0"));
    assert!(!normal_exhausted);
    assert_eq!(
        normal_map.get("tls_mod").map(String::as_str),
        Some("crate::net::tls")
    );
    assert_eq!(
        normal_map.get("Config").map(String::as_str),
        Some("crate::net::tls::Config")
    );
    assert!(!normal_map.contains_key("_"));
    assert!(normal_all.contains("crate::net::tls"));
    assert!(normal_all.contains("crate::net::tls::Config"));
    assert!(normal_all.contains("crate::net::tls::*"));
    assert!(normal_all.contains("crate::net::client"));

    // Assert: within-depth byte amplification stops cleanly and flags exhaustion.
    assert!(byte_exhausted);
    assert!(!byte_all.is_empty());
    assert!(byte_all.len() < 300);
    assert!(byte_all.len() <= super::MAX_RUST_USE_EXPANSIONS);
    assert!(total_import_bytes(&byte_map, &byte_all) <= super::MAX_RUST_USE_BYTES);

    // Assert: splitting across many `use` items shares the single file-wide expansion budget
    // (68 `scoped_use_list` branch expansions + 4,028 leaf entries = 4,096 total expansions).
    assert!(multi_exhausted);
    assert_eq!(multi_all.len(), super::MAX_RUST_USE_EXPANSIONS - 68);
    assert!(total_import_bytes(&multi_map, &multi_all) <= super::MAX_RUST_USE_BYTES);
}

#[test]
fn test_rust_non_leaf_use_list_amplification_halts_within_budget() {
    // Arrange: 400 KB outer prefix fanned out into 5,000 empty nested `scoped_use_list` branches
    // plus a trailing import; hitting the byte budget must halt immediately and flag exhaustion.
    let huge_prefix = "a".repeat(400_000);
    let mut branches = String::new();
    for i in 0..5_000 {
        if i > 0 {
            branches.push_str(", ");
        }
        write!(branches, "b{i}::{{}}").unwrap();
    }
    let src = format!("use {huge_prefix}::{{{branches}}};\nuse std::fmt::Display;\n");
    let tree = parse_source(LanguageId::Rust, &src).unwrap();

    // Act
    let start = Instant::now();
    let (map, all, exhausted) =
        extract_imports_checked(LanguageId::Rust, tree.root_node(), src.as_bytes());
    let elapsed = start.elapsed();

    // Assert: outer branch consumes 400 KB; b0::{} exceeds 512 KiB and fails closed without
    // silently returning a partial import set.
    assert!(
        elapsed.as_millis() < 3_000,
        "non-leaf use_list bomb took {elapsed:?}"
    );
    assert!(exhausted);
    assert!(all.is_empty());
    assert!(total_import_bytes(&map, &all) <= super::MAX_RUST_USE_BYTES);
}

#[test]
fn test_rust_long_mod_prefix_indexes_functions_in_linear_trie_memory() {
    // Arrange: 100 KB `mod` name with 1,500 functions
    let mod_name = "m".repeat(100_000);
    let mut src = format!("pub mod {mod_name} {{\n");
    for i in 0..1_500 {
        writeln!(src, "    pub fn f{i}() {{}}").unwrap();
    }
    src.push_str("}\n");
    let tree = parse_source(LanguageId::Rust, &src).unwrap();

    // Act
    let symbols = build_cached_symbol_index(LanguageId::Rust, tree.root_node(), src.as_bytes());
    let total_key_bytes: usize = symbols.keys().map(str::len).sum();

    // Assert
    assert!(symbols.contains_key(&mod_name));
    assert!(symbols.contains_key(&format!("{mod_name}.f0")));
    assert!(symbols.contains_key(&format!("{mod_name}.f1499")));
    assert_eq!(symbols.len(), 1_501);
    assert!(
        total_key_bytes < 150_000,
        "trie key bytes {total_key_bytes} should be O(N), not O(N^2)"
    );
}

#[test]
fn test_rust_extract_imports_strips_inline_comments_and_whitespace() {
    // Arrange
    let src = concat!(
        "use std /* c */ :: collections :: { HashMap /* d */ as Map, BTreeSet };\n",
        "use std::io::prelude /* w */ :: /* x */ *;\n",
        "use ::core /* r */ :: fmt :: Display;\n",
    );
    let tree = parse_source(LanguageId::Rust, src).unwrap();

    // Act
    let (map, all) = extract_imports(LanguageId::Rust, tree.root_node(), src.as_bytes());

    // Assert
    assert_eq!(
        map.get("Map").map(String::as_str),
        Some("std::collections::HashMap")
    );
    assert_eq!(
        map.get("BTreeSet").map(String::as_str),
        Some("std::collections::BTreeSet")
    );
    assert_eq!(
        map.get("Display").map(String::as_str),
        Some("::core::fmt::Display")
    );
    assert!(all.contains("std::io::prelude::*"));
    assert!(
        !all.iter()
            .any(|imp| imp.contains("/*") || imp.contains(' ')),
        "comments or whitespace leaked into Rust imports: {all:?}"
    );
}

#[test]
fn test_rust_self_alias_and_leading_colon_scoped_use_lists() {
    // Arrange
    let self_src = "use self as s;\nuse {self as s2};\nuse self as _;\n";
    let root_plain_src =
        "use ::std;\nuse ::std::io;\nuse ::std::fmt::Display as FmtDisplay;\nuse ::core::*;\n";
    let root_list_src =
        "use ::{std, std::{io, fmt::Display as FmtDisplay}, core::*};\nuse ::std::{self};\n";

    let self_tree = parse_source(LanguageId::Rust, self_src).unwrap();
    let plain_tree = parse_source(LanguageId::Rust, root_plain_src).unwrap();
    let list_tree = parse_source(LanguageId::Rust, root_list_src).unwrap();

    // Act
    let (self_map, self_all) =
        extract_imports(LanguageId::Rust, self_tree.root_node(), self_src.as_bytes());
    let (plain_map, plain_all) = extract_imports(
        LanguageId::Rust,
        plain_tree.root_node(),
        root_plain_src.as_bytes(),
    );
    let (list_map, list_all) = extract_imports(
        LanguageId::Rust,
        list_tree.root_node(),
        root_list_src.as_bytes(),
    );

    // Assert: `use self as s;` maps to `"self"` instead of empty string
    assert_eq!(self_map.get("s").map(String::as_str), Some("self"));
    assert_eq!(self_map.get("s2").map(String::as_str), Some("self"));
    assert!(!self_map.contains_key("_"));
    assert!(self_all.contains("self"));
    assert!(!self_all.contains(""));

    // Assert: `use ::{...};` preserves leading `::` identically to `use ::...;` without `::::`
    assert_eq!(list_map, plain_map);
    assert_eq!(list_all, plain_all);
    assert_eq!(list_map.get("std").map(String::as_str), Some("::std"));
    assert_eq!(list_map.get("io").map(String::as_str), Some("::std::io"));
    assert_eq!(
        list_map.get("FmtDisplay").map(String::as_str),
        Some("::std::fmt::Display")
    );
    assert!(list_all.contains("::core::*"));
    assert!(
        !list_all.iter().any(|imp| imp.contains("::::")),
        "double-joined leading colons in Rust imports: {list_all:?}"
    );
}

#[test]
fn test_rust_impl_base_type_handles_dyn_bounded_pointer_hrtb_tuple_array_and_fn() {
    // Arrange: Rust impl blocks on dyn/bounded/HRTB/raw-pointer/fn/tuple/array target types
    let src = concat!(
        "pub trait Plugin {}\n",
        "pub trait Raw { fn raw_len(&self) -> usize; }\n",
        "pub trait Foo { fn run(&self); }\n",
        "impl dyn Plugin { pub fn direct(&self) {} }\n",
        "impl dyn crate::Plugin + Send + 'static { pub fn bounded(&self) {} }\n",
        "impl dyn for<'a> Plugin + Sync { pub fn hrtb(&self) {} }\n",
        "impl<T> Raw for *const T { fn raw_len(&self) -> usize { 1 } }\n",
        "impl Foo for fn(i32) -> i32 { fn run(&self) {} }\n",
        "impl Foo for (i32, i32) { fn run(&self) {} }\n",
        "impl Foo for [u8; 4] { fn run(&self) {} }\n",
    );
    let tree = parse_source(LanguageId::Rust, src).unwrap();

    // Act
    let index = build_cached_symbol_index(LanguageId::Rust, tree.root_node(), src.as_bytes());

    // Assert: every impl target produces a whitespace-free addressable key
    for key in [
        "Plugin.direct",
        "Plugin.bounded",
        "Plugin.hrtb",
        "T::Raw.raw_len",
        "fn(i32)->i32::Foo.run",
        "(i32,i32)::Foo.run",
        "[u8;4]::Foo.run",
    ] {
        assert!(
            index.get(key).is_some(),
            "expected Rust impl symbol {key:?} in index; keys={:?}",
            index.keys().collect::<Vec<_>>()
        );
    }
    assert!(
        index.keys().all(|k| !k.chars().any(char::is_whitespace)),
        "indexed Rust symbol keys must not contain whitespace: {:?}",
        index.keys().collect::<Vec<_>>()
    );
}

#[test]
fn test_rust_extern_crate_and_inline_mod_imports_extracted() {
    // Arrange
    let src = concat!(
        "extern crate alloc;\n",
        "extern crate foo as bar;\n",
        "pub mod inner {\n",
        "    use crate::crypto::verify as v;\n",
        "    pub fn check() { v(); }\n",
        "}\n",
    );
    let tree = parse_source(LanguageId::Rust, src).unwrap();

    // Act
    let (map, all) = extract_imports(LanguageId::Rust, tree.root_node(), src.as_bytes());

    // Assert: extern crates populate root map+all; inline mod `use` populates file `all` only
    assert_eq!(map.get("alloc").map(String::as_str), Some("alloc"));
    assert_eq!(map.get("bar").map(String::as_str), Some("foo"));
    assert!(!map.contains_key("v"));
    assert!(all.contains("alloc"));
    assert!(all.contains("foo"));
    assert!(all.contains("crate::crypto::verify"));
}

#[test]
fn test_rust_impl_outer_attributes_propagate_as_shared_prefix_to_members() {
    // Arrange (M11a)
    let src = concat!(
        "#[cfg(feature = \"strict\")]\n",
        "#[attr]\n",
        "impl Auth {\n",
        "    #[inline]\n",
        "    pub fn verify() -> bool { true }\n",
        "    pub fn audit() -> bool { false }\n",
        "}\n",
    );
    let tree = parse_source(LanguageId::Rust, src).unwrap();
    let root = tree.root_node();

    // Act
    let index = build_cached_symbol_index(LanguageId::Rust, root, src.as_bytes());
    let verify = index.get("Auth.verify").unwrap()[0].resolve(root).unwrap();
    let audit = index.get("Auth.audit").unwrap()[0].resolve(root).unwrap();

    // Assert
    let texts = |nodes: &[tree_sitter::Node<'_>]| -> Vec<&str> {
        nodes
            .iter()
            .map(|n| super::node_text(*n, src.as_bytes()))
            .collect()
    };
    assert_eq!(
        texts(&verify.prefix_nodes),
        vec!["#[cfg(feature = \"strict\")]", "#[attr]", "#[inline]"]
    );
    assert_eq!(
        texts(&audit.prefix_nodes),
        vec!["#[cfg(feature = \"strict\")]", "#[attr]"]
    );
}

#[test]
fn test_collect_rust_fn_body_imports_captures_const_static_return_and_call_arg_blocks() {
    // Arrange (Pass 36 #16)
    use std::collections::BTreeSet;
    let src = concat!(
        "const X: usize = { use external_crate::CONST_VAL; CONST_VAL };\n",
        "static Y: usize = { use external_crate::STATIC_VAL; STATIC_VAL };\n",
        "pub fn f() -> usize { return { use external_crate::helper; helper() }; }\n",
        "pub fn g() { sink({ use external_crate::arg_fn; arg_fn() }); }\n",
        "pub fn h() -> [usize; 1] { [{ use external_crate::arr_val; arr_val }] }\n",
    );
    let tree = parse_source(LanguageId::Rust, src).unwrap();
    let mut all = BTreeSet::new();

    // Act
    let exhausted = super::collect_rust_fn_body_imports(tree.root_node(), src.as_bytes(), &mut all);

    // Assert
    assert!(!exhausted);
    for expected in [
        "external_crate::CONST_VAL",
        "external_crate::STATIC_VAL",
        "external_crate::helper",
        "external_crate::arg_fn",
        "external_crate::arr_val",
    ] {
        assert!(all.contains(expected), "missing {expected} in {all:?}");
    }
}

#[test]
fn test_rust_indexes_union_items_at_top_level_and_in_mods() {
    // Arrange (Pass 38 #15)
    let src = concat!(
        "#[repr(C)]\n",
        "pub union MyUnion { pub a: u8, pub b: u16 }\n",
        "pub mod inner { pub union NestedUnion { pub x: i32, pub y: f32 } }\n",
    );
    let tree = parse_source(LanguageId::Rust, src).unwrap();

    // Act
    let index = build_cached_symbol_index(LanguageId::Rust, tree.root_node(), src.as_bytes());

    // Assert
    assert!(index.contains_key("MyUnion"));
    assert!(index.contains_key("inner.NestedUnion"));
}

#[test]
fn test_rust_trait_impl_fallback_and_double_colon_selectors() {
    use crate::extractors::ExtractorRegistry;
    use crate::models::SliceKind;
    use std::fs;
    use tempfile::TempDir;

    // Arrange
    let dir = TempDir::new().unwrap();
    let src = concat!(
        "pub struct ImplName;\n",
        "impl ImplName { pub const DEFAULT: &str = \"cpython\"; }\n",
        "impl std::str::FromStr for ImplName {\n",
        "    type Err = ();\n",
        "    fn from_str(s: &str) -> Result<Self, ()> { Ok(ImplName) }\n",
        "}\n",
        "pub mod nested { pub struct S; impl Default for S { fn default() -> Self { S } } }\n",
    );
    fs::write(dir.path().join("impl.rs"), src).unwrap();
    let mut reg = ExtractorRegistry::new();
    let ex = |r: &mut ExtractorRegistry, sel: &str, sl: SliceKind| {
        r.extract(dir.path(), "impl.rs", Some(sel), sl).unwrap()
    };

    // Act
    let by_dot = ex(&mut reg, "ImplName.from_str", SliceKind::Body);
    let by_colons = ex(&mut reg, "ImplName::from_str", SliceKind::Body);
    let by_trait_colons = ex(&mut reg, "ImplName::FromStr::from_str", SliceKind::Body);
    let by_trait_dot = ex(&mut reg, "ImplName::FromStr.from_str", SliceKind::Body);
    let assoc_const = ex(&mut reg, "ImplName::DEFAULT", SliceKind::Value);
    let nested_trait = ex(&mut reg, "nested::S::default", SliceKind::Signature);
    let nested_mixed = ex(&mut reg, "nested::S::Default.default", SliceKind::Signature);

    // Assert
    assert_eq!(by_dot.sig, by_trait_dot.sig);
    assert_eq!(by_colons.sig, by_trait_dot.sig);
    assert_eq!(by_trait_colons.sig, by_trait_dot.sig);
    assert_eq!(assoc_const.snapshot.as_deref(), Some("\"cpython\""));
    assert_eq!(nested_trait.sig, nested_mixed.sig);
    assert!(
        nested_trait
            .snapshot
            .as_deref()
            .unwrap()
            .contains("fn default()")
    );
}

#[test]
fn test_rust_trait_impl_multi_trait_ambiguity_hint_and_exists() {
    use crate::errors::ClaimLockError;
    use crate::extractors::ExtractorRegistry;
    use crate::models::{IssueKind, SliceKind};
    use std::fs;
    use tempfile::TempDir;

    // Arrange
    let dir = TempDir::new().unwrap();
    let src = concat!(
        "pub struct ImplName;\n",
        "pub trait Alpha { fn run(&self) -> u32; }\n",
        "pub trait Beta { fn run(&self) -> u32; }\n",
        "impl Alpha for ImplName { fn run(&self) -> u32 { 1 } }\n",
        "impl Beta for ImplName { fn run(&self) -> u32 { 2 } }\n",
    );
    fs::write(dir.path().join("multi.rs"), src).unwrap();
    let mut reg = ExtractorRegistry::new();

    // Act
    let ambig_run = reg
        .extract(
            dir.path(),
            "multi.rs",
            Some("ImplName.run"),
            SliceKind::Body,
        )
        .unwrap_err();
    let exists_run = reg
        .extract(
            dir.path(),
            "multi.rs",
            Some("ImplName.run"),
            SliceKind::Exists,
        )
        .unwrap();

    // Assert
    assert_eq!(exists_run.canonical, "exists");
    match ambig_run {
        ClaimLockError::TargetResolution {
            kind: IssueKind::AmbiguousTarget,
            detail,
            ..
        } => {
            assert!(detail.contains("ImplName::Alpha.run"), "got: {detail}");
            assert!(detail.contains("ImplName::Beta.run"), "got: {detail}");
        }
        other => panic!("expected AmbiguousTarget with trait hints, got {other:?}"),
    }
}
