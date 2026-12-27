use super::{
    is_pure_relative_mod_alias, is_pure_super_chain, is_rust_std_extern_prelude,
    is_self_prefixed_in_frame,
};

#[test]
fn test_rust_use_select_helpers_classify_std_extern_prelude_and_aliases() {
    // Arrange & Act & Assert
    assert!(is_rust_std_extern_prelude("std"));
    assert!(is_rust_std_extern_prelude("core"));
    assert!(is_rust_std_extern_prelude("alloc"));
    assert!(!is_rust_std_extern_prelude("serde"));

    assert!(is_pure_super_chain("super::super"));
    assert!(is_pure_relative_mod_alias("crate"));
    assert!(is_self_prefixed_in_frame("std", "std::println", 0, 0));
    assert!(!is_self_prefixed_in_frame("std", "crate::other::std", 0, 0));
}

#[test]
fn test_select_frame_use_bindings_retains_external_non_self_when_skip_self_prefixed() {
    use std::collections::{BTreeMap, BTreeSet};

    use super::super::rust_items::{RustNs, RustOwnItems};
    use super::super::rust_scopes::RustModScopes;
    use super::super::rust_scopes::RustRootScopeInfo;
    use super::{InlineItemNs, RustUseSelectOpts, select_frame_use_bindings};

    // Arrange (Pass 43 #13): frame 0 has `use crate::other::std;` + `use std::f as std;` + `use self::local_fn as std;`
    let mut map = BTreeMap::new();
    map.insert("std".to_owned(), "std::f".to_owned());
    let mut extra_uses = BTreeMap::new();
    extra_uses.insert(
        "std".to_owned(),
        vec!["crate::other::std".to_owned(), "self::local_fn".to_owned()],
    );
    let mut items = RustOwnItems::default();
    items.values.insert("local_fn".to_owned());
    let root_info = RustRootScopeInfo {
        use_map: BTreeMap::new(),
        extra_uses,
        externs: BTreeMap::new(),
        globs: Vec::new(),
        own_items: items,
    };
    let scopes = RustModScopes::new(&map, &root_info);
    let selected = select_frame_use_bindings(
        &scopes.frames[0],
        "std",
        RustUseSelectOpts {
            frame_idx: 0,
            enclosing_mod: 0,
            ns: RustNs::Type,
            allow_const: false,
            skip_self_prefixed: true,
            has_external_type_source: true,
        },
        |_| InlineItemNs::Unknown,
    );
    let selected_set: BTreeSet<&str> = selected.into_iter().collect();
    assert_eq!(selected_set, BTreeSet::from(["crate::other::std"]));
}

#[test]
fn test_rust_pass45_h16_globs_disable_ns_pruning_and_macro_export_allows_type_shadow() {
    use std::collections::{BTreeMap, BTreeSet};

    use super::super::rust_items::{RustNs, RustOwnItems};
    use super::super::rust_scopes::{RustModScopes, RustRootScopeInfo};
    use super::{InlineItemNs, RustUseSelectOpts, select_frame_use_bindings};

    // Arrange (1): frame with `external_globs` (`use ext::*;`) must NOT prune `is_local_type_only`
    // or `is_local_value_only`.
    let mut items = RustOwnItems::default();
    items.types.insert("Thing".to_owned());
    items.values.insert("val_fn".to_owned());
    let root_ext_glob = RustRootScopeInfo {
        use_map: BTreeMap::from([
            ("Thing".to_owned(), "self::Thing".to_owned()),
            ("val_fn".to_owned(), "self::val_fn".to_owned()),
        ]),
        extra_uses: BTreeMap::new(),
        externs: BTreeMap::new(),
        globs: vec!["ext".to_owned()],
        own_items: items,
    };
    let scopes_ext = RustModScopes::new(&root_ext_glob.use_map, &root_ext_glob);
    let val_via_ext = select_frame_use_bindings(
        &scopes_ext.frames[0],
        "Thing",
        RustUseSelectOpts {
            frame_idx: 0,
            enclosing_mod: 0,
            ns: RustNs::Value,
            allow_const: false,
            skip_self_prefixed: false,
            has_external_type_source: false,
        },
        |_| InlineItemNs::Unknown,
    );
    let ty_via_ext = select_frame_use_bindings(
        &scopes_ext.frames[0],
        "val_fn",
        RustUseSelectOpts {
            frame_idx: 0,
            enclosing_mod: 0,
            ns: RustNs::Type,
            allow_const: false,
            skip_self_prefixed: false,
            has_external_type_source: false,
        },
        |_| InlineItemNs::Unknown,
    );

    // Arrange (2): `RustNs::Macro` must ignore `is_local_type_only` because `#[macro_export]`
    // exports macros to crate root alongside `pub struct mac_name {}`.
    let macro_root = RustRootScopeInfo {
        use_map: BTreeMap::from([("my_mac".to_owned(), "crate::mac_name".to_owned())]),
        extra_uses: BTreeMap::new(),
        externs: BTreeMap::new(),
        globs: Vec::new(),
        own_items: {
            let mut own = RustOwnItems::default();
            own.types.insert("mac_name".to_owned());
            own
        },
    };
    let scopes_mac = RustModScopes::new(&macro_root.use_map, &macro_root);
    let mac_selected = select_frame_use_bindings(
        &scopes_mac.frames[0],
        "my_mac",
        RustUseSelectOpts {
            frame_idx: 0,
            enclosing_mod: 0,
            ns: RustNs::Macro,
            allow_const: false,
            skip_self_prefixed: false,
            has_external_type_source: false,
        },
        |_| InlineItemNs::TypeOnly,
    );

    // Assert
    assert_eq!(
        val_via_ext.into_iter().collect::<BTreeSet<_>>(),
        BTreeSet::from(["self::Thing"])
    );
    assert_eq!(
        ty_via_ext.into_iter().collect::<BTreeSet<_>>(),
        BTreeSet::from(["self::val_fn"])
    );
    assert_eq!(mac_selected, vec!["crate::mac_name"]);
}

#[test]
fn test_rust_pass45_h16_macro_export_and_glob_frames_e2e() {
    use crate::extractors::languages::{LanguageId, parse_source};
    use crate::extractors::treesitter::{ParsedSource, extract_from_tree_cached};
    use crate::models::SliceKind;

    // Arrange (3): end-to-end Rust extraction with `use super::*;` glob + `#[macro_export]`
    let e2e_src = concat!(
        "mod inner_def {\n",
        "    #[macro_export]\n",
        "    macro_rules! mac_name { () => {} }\n",
        "}\n",
        "pub struct mac_name {}\n",
        "mod sub {\n",
        "    use crate::mac_name as my_mac;\n",
        "    pub fn run() { my_mac!(); }\n",
        "}\n",
        "mod types_base { pub fn Thing() {} }\n",
        "mod mid {\n",
        "    use super::types_base::*;\n",
        "    pub struct Thing;\n",
        "    use self::Thing as LocalThing;\n",
        "    pub fn call_thing() { LocalThing(); }\n",
        "}\n",
    );
    let parsed = ParsedSource::new(
        LanguageId::Rust,
        e2e_src.to_owned(),
        parse_source(LanguageId::Rust, e2e_src).unwrap(),
    );
    let sub_deps = extract_from_tree_cached(&parsed, Some("sub.run"), SliceKind::Deps, "sub.run")
        .unwrap()
        .canonical;
    let mid_deps =
        extract_from_tree_cached(&parsed, Some("mid.call_thing"), SliceKind::Deps, "mid.call")
            .unwrap()
            .canonical;

    // Assert
    assert!(
        sub_deps.contains("call:crate::mac_name!") && sub_deps.contains("import:crate::mac_name"),
        "sub_deps={sub_deps:?}"
    );
    assert!(
        mid_deps.contains("call:self::Thing") && mid_deps.contains("import:self::Thing"),
        "mid_deps={mid_deps:?}"
    );
}
