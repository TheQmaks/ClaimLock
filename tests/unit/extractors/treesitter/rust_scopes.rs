use std::collections::HashSet;

use super::*;

#[test]
fn test_rust_mod_scopes_resolves_super_crate_and_deep_globs_without_cloning() {
    // Arrange
    let mut root_map = BTreeMap::new();
    root_map.insert("helper".to_owned(), "v1::helper".to_owned());
    root_map.insert("sub".to_owned(), "v1::sub".to_owned());
    let mut root_externs = BTreeMap::new();
    root_externs.insert("ext".to_owned(), "external_crate".to_owned());

    let root_info = RustRootScopeInfo {
        use_map: BTreeMap::new(),
        extra_uses: BTreeMap::new(),
        externs: root_externs,
        globs: vec!["v1::prelude::*".to_owned()],
        own_items: RustOwnItems::default(),
    };

    let mut scopes = RustModScopes::new(&root_map, &root_info);

    // Act & Assert: frame 1 with explicit `use super::helper;`
    let mut m1_map = BTreeMap::new();
    m1_map.insert("h".to_owned(), "super::helper".to_owned());
    let m1_all: BTreeSet<String> = ["super::helper".to_owned()].into_iter().collect();
    scopes.push_frame(m1_map, &m1_all, RustOwnItems::default(), true);
    assert_eq!(
        scopes.resolve_ident("h", RustNs::Value).as_deref(),
        Some("v1::helper")
    );
    assert_eq!(
        scopes
            .resolve_scoped(&["super", "sub", "run"], RustNs::Value)
            .as_deref(),
        Some("v1::sub::run")
    );
    assert_eq!(
        scopes.resolve_ident("ext", RustNs::Type).as_deref(),
        Some("external_crate")
    );
    assert_eq!(
        scopes.resolve_relative_import("super::helper").as_deref(),
        Some("v1::helper")
    );

    // Frame 2 with `use super::super::*;` and `use crate::*;`
    let m2_all: BTreeSet<String> = ["super::super::*".to_owned(), "crate::*".to_owned()]
        .into_iter()
        .collect();
    scopes.push_frame(BTreeMap::new(), &m2_all, RustOwnItems::default(), true);
    assert_eq!(
        scopes.resolve_ident("helper", RustNs::Value).as_deref(),
        Some("v1::helper")
    );
    assert_eq!(
        scopes
            .resolve_scoped(&["crate", "helper"], RustNs::Value)
            .as_deref(),
        Some("v1::helper")
    );
    assert!(scopes.has_active_external_globs());
    let mut emitted = BTreeSet::new();
    scopes.collect_active_external_globs(&mut emitted);
    assert_eq!(
        emitted.into_iter().collect::<Vec<_>>(),
        vec!["import:v1::prelude::*".to_owned()]
    );
    assert!(!scopes.has_active_external_globs());
    scopes.pop_mod();
    scopes.pop_mod();
    assert!(scopes.is_at_root());
}

#[test]
fn test_rust_mod_scopes_own_item_shadows_super_glob_and_deep_chain_overflow_fails_closed() {
    // Arrange: root has `use v1::verify;` and `fn root_only() {}`; mod inner has `use super::*;`
    // and its own `fn verify()`.
    let mut root_map = BTreeMap::new();
    root_map.insert("verify".to_owned(), "v1::verify".to_owned());
    let root_info = RustRootScopeInfo {
        use_map: BTreeMap::new(),
        extra_uses: BTreeMap::new(),
        externs: BTreeMap::new(),
        globs: Vec::new(),
        own_items: RustOwnItems {
            values: HashSet::from(["root_only".to_owned()]),
            ..RustOwnItems::default()
        },
    };
    let mut scopes = RustModScopes::new(&root_map, &root_info);
    let super_glob: BTreeSet<String> = ["super::*".to_owned()].into_iter().collect();

    // Act 1: inner mod with own `verify` shadows `use super::*`; mod without `use super::*` does not see root items
    scopes.push_frame(
        BTreeMap::new(),
        &super_glob,
        RustOwnItems {
            values: HashSet::from(["verify".to_owned()]),
            ..RustOwnItems::default()
        },
        true,
    );
    assert_eq!(scopes.resolve_ident("verify", RustNs::Value), None);
    assert!(scopes.has_local_item("verify", RustNs::Value));
    assert!(scopes.has_local_item("root_only", RustNs::Value));
    scopes.pop_mod();

    scopes.push_frame(
        BTreeMap::new(),
        &BTreeSet::new(),
        RustOwnItems::default(),
        true,
    );
    assert!(!scopes.has_local_item("root_only", RustNs::Value));
    scopes.pop_mod();

    // Act 2: 20 nested mods resolve cleanly without silent fail-open (previously cut off at 16)
    for _ in 0..20 {
        scopes.push_frame(BTreeMap::new(), &super_glob, RustOwnItems::default(), true);
    }
    assert!(!scopes.overflowed());
    assert_eq!(
        scopes.resolve_ident("verify", RustNs::Value).as_deref(),
        Some("v1::verify")
    );

    // Act 3: pushing past MAX_TRACKED_FRAMES sets overflowed for fail-closed handling
    for _ in 0..MAX_TRACKED_FRAMES {
        scopes.push_frame(BTreeMap::new(), &super_glob, RustOwnItems::default(), true);
    }
    assert!(scopes.overflowed());
}

#[test]
fn test_rust_field_expr_self_crate_aliases_and_linear_glob_emission() {
    // Arrange (Pass 35 #3 & #13)
    use std::fmt::Write as _;
    use std::time::{Duration, Instant};

    use crate::extractors::languages::{LanguageId, parse_source};
    use crate::extractors::treesitter::{ParsedSource, extract_from_tree_cached};
    use crate::models::SliceKind;

    let extract = |src: &str, sel: &str| {
        let parsed = ParsedSource::new(
            LanguageId::Rust,
            src.to_owned(),
            parse_source(LanguageId::Rust, src).unwrap(),
        );
        extract_from_tree_cached(&parsed, Some(sel), SliceKind::Deps, "a.rs")
            .unwrap()
            .canonical
    };

    let field_src = concat!(
        "use root_pkg::CLIENT;\n",
        "mod inner {\n",
        "    use inner_pkg::CLIENT;\n",
        "    use local_pkg::SVC;\n",
        "    pub fn run() { CLIENT.send(); SVC.ping(); }\n",
        "}\n",
        "mod isolated {\n",
        "    static CLIENT: u8 = 0;\n",
        "    pub fn run() { CLIENT.send(); }\n",
        "}\n",
        "pub fn fn_local() {\n",
        "    use fn_pkg::CLIENT;\n",
        "    CLIENT.send();\n",
        "}\n",
    );
    let alias_src = concat!(
        "use pkg_real::foo;\n",
        "use crate::foo as root_bar;\n",
        "pub fn call_root() { root_bar(); }\n",
        "mod m {\n",
        "    use mod_pkg::foo;\n",
        "    use self::foo as mod_bar;\n",
        "    pub fn call_mod() { mod_bar(); }\n",
        "}\n",
    );

    let mut glob_src = String::new();
    for i in 0..1_500 {
        writeln!(glob_src, "use p{i}::*;").unwrap();
    }
    glob_src.push_str("pub fn f() {\n");
    for i in 0..1_000 {
        writeln!(glob_src, "    let _ = x{i};").unwrap();
    }
    glob_src.push_str("}\n");

    // Act
    let inner_d = extract(field_src, "inner.run");
    let iso_d = extract(field_src, "isolated.run");
    let fn_d = extract(field_src, "fn_local");
    let root_alias = extract(alias_src, "call_root");
    let mod_alias = extract(alias_src, "m.call_mod");
    let start = Instant::now();
    let glob_d = extract(&glob_src, "f");
    let elapsed = start.elapsed();

    // Assert (#13: field_expression + self:: / crate:: alias resolution)
    assert!(inner_d.contains("call:inner_pkg::CLIENT.send"), "{inner_d}");
    assert!(inner_d.contains("call:local_pkg::SVC.ping"), "{inner_d}");
    assert!(!inner_d.contains("root_pkg"), "{inner_d}");
    assert_eq!(iso_d, "call:*.send");
    assert!(fn_d.contains("call:fn_pkg::CLIENT.send"), "{fn_d}");
    // Pass 48 #23: external block-local `use fn_pkg::CLIENT` may occupy a different namespace than
    // outer `root_pkg::CLIENT`, so sound cross-namespace fallback retains both Value targets.
    assert!(fn_d.contains("call:root_pkg::CLIENT.send"), "{fn_d}");
    assert_eq!(root_alias, "call:pkg_real::foo\nimport:pkg_real::foo");
    assert_eq!(mod_alias, "call:mod_pkg::foo\nimport:mod_pkg::foo");

    // Assert (#3: O(G) glob emission completes fast without O(N*G^2) blowup)
    assert!(glob_d.contains("import:p0::*"));
    assert!(glob_d.contains("import:p1499::*"));
    assert!(
        elapsed < Duration::from_secs(8),
        "Rust external glob emission regressed to super-linear time: {elapsed:?}"
    );
}

#[test]
fn test_rust_deep_scope_traversal_is_memoized_fast_and_pathological_walks_charge_budget() {
    // Arrange (#11):
    // 1. 25 nested `mod`s with `use super::x as x;` + `use ext::*;` + 2,500 repeated calls inside
    //    must finish rapidly via O(1) cached active-glob check and per-frame memoization.
    use std::fmt::Write as _;
    use std::time::{Duration, Instant};

    use crate::errors::ClaimLockError;
    use crate::extractors::languages::{LanguageId, parse_source};
    use crate::extractors::treesitter::{ParsedSource, extract_from_tree_cached};
    use crate::models::{IssueKind, SliceKind};

    let mut chain_src = String::from("use ext::real_fn;\nuse ext::*;\npub fn outer() {\n");
    for i in 0..25usize {
        if i == 0 {
            writeln!(
                chain_src,
                "mod m0 {{ use super::real_fn as x; use super::*;"
            )
            .unwrap();
        } else {
            writeln!(chain_src, "mod m{i} {{ use super::x as x; use super::*;").unwrap();
        }
    }
    chain_src.push_str("fn run() {\n");
    for _ in 0..2_500usize {
        chain_src.push_str("    x();\n");
    }
    chain_src.push_str("}\n");
    for _ in 0..25usize {
        chain_src.push_str("}\n");
    }
    chain_src.push_str("}\n");

    let chain_parsed = ParsedSource::new(
        LanguageId::Rust,
        chain_src.clone(),
        parse_source(LanguageId::Rust, &chain_src).unwrap(),
    );

    // 2. Pathological 100 nested local-item blocks (AST depth < 256) with 22,000 distinct unknown
    //    idents (~2.2M scope-walk steps > 2M ExtractionBudget) must charge ExtractionBudget and
    //    fail closed instead of burning CPU uncharged.
    let mut bomb_src = String::from("use ext::anchor;\npub fn bomb() {\n");
    for i in 0..100usize {
        writeln!(bomb_src, "{{ fn d{i}() {{}}").unwrap();
    }
    for i in 0..22_000usize {
        writeln!(bomb_src, "let _ = u{i};").unwrap();
    }
    for _ in 0..100usize {
        bomb_src.push_str("}\n");
    }
    bomb_src.push_str("}\n");
    let bomb_parsed = ParsedSource::new(
        LanguageId::Rust,
        bomb_src.clone(),
        parse_source(LanguageId::Rust, &bomb_src).unwrap(),
    );

    // Act
    let start = Instant::now();
    let chain_deps =
        extract_from_tree_cached(&chain_parsed, Some("outer"), SliceKind::Deps, "chain.rs")
            .unwrap();
    let elapsed = start.elapsed();

    let bomb_err = extract_from_tree_cached(&bomb_parsed, Some("bomb"), SliceKind::Deps, "bomb.rs")
        .unwrap_err();

    // Assert
    assert!(chain_deps.canonical.contains("call:ext::real_fn"));
    assert!(
        elapsed < Duration::from_secs(8),
        "Rust deep scope traversal regressed to super-linear time: {elapsed:?}"
    );
    assert!(
        matches!(
            bomb_err,
            ClaimLockError::TargetResolution {
                kind: IssueKind::Broken,
                ref detail,
                ..
            } if detail.contains("node visits")
        ),
        "expected ExtractionBudget node-visits error on pathological deep blocks, got: {bomb_err:?}"
    );
}

#[test]
fn test_rust_glob_classification_handles_multihop_and_parent_frame_relative_aliases() {
    // Arrange (Pass 41 #10): multi-hop, parent-frame fn-local, nested block, and re-exported globs
    use crate::extractors::languages::{LanguageId, parse_source};
    use crate::extractors::treesitter::{ParsedSource, extract_from_tree_cached};
    use crate::models::SliceKind;

    let src = concat!(
        "use v1::root_helper;\n",
        "pub fn root_fn() {}\n",
        "pub mod multihop {\n",
        "    use glob_pkg::*;\n",
        "    use super as a;\n",
        "    use a as b;\n",
        "    use b::*;\n",
        "    pub fn run() { root_fn(); root_helper(); }\n",
        "}\n",
        "pub mod outer {\n",
        "    use glob_pkg::*;\n",
        "    pub use super as p;\n",
        "    pub fn via_parent() { use p::*; root_fn(); root_helper(); }\n",
        "    pub fn via_nested() { use p as q; { use q::*; root_fn(); root_helper(); } }\n",
        "    pub mod child {\n",
        "        use glob_pkg::*;\n",
        "        use super::p;\n",
        "        use p::*;\n",
        "        pub fn run() { root_fn(); root_helper(); }\n",
        "    }\n",
        "}\n",
    );
    let parsed = ParsedSource::new(
        LanguageId::Rust,
        src.to_owned(),
        parse_source(LanguageId::Rust, src).unwrap(),
    );
    let extract = |sel: &str| {
        extract_from_tree_cached(&parsed, Some(sel), SliceKind::Deps, sel)
            .unwrap()
            .canonical
    };

    // Act & Assert
    let expected = "call:root_fn\ncall:v1::root_helper\nimport:v1::root_helper";
    assert_eq!(extract("multihop.run"), expected);
    assert_eq!(extract("outer.child.run"), expected);
    for sel in ["outer.via_parent", "outer.via_nested"] {
        let deps = extract(sel);
        assert!(
            deps.contains("call:root_fn")
                && deps.contains("call:v1::root_helper")
                && deps.contains("import:v1::root_helper")
                && !deps.contains("glob_pkg::*"),
            "{sel} unexpected deps: {deps:?}"
        );
    }
}

#[test]
fn test_rust_cyclic_glob_alias_fails_closed() {
    // Arrange (Pass 41 #10)
    use crate::errors::ClaimLockError;
    use crate::extractors::languages::{LanguageId, parse_source};
    use crate::extractors::treesitter::{ParsedSource, extract_from_tree_cached};
    use crate::models::{IssueKind, SliceKind};

    let cyclic = "pub mod bad { use b as a; use a as b; use a::*; pub fn f() {} }\n";
    let parsed = ParsedSource::new(
        LanguageId::Rust,
        cyclic.to_owned(),
        parse_source(LanguageId::Rust, cyclic).unwrap(),
    );

    // Act
    let err =
        extract_from_tree_cached(&parsed, Some("bad.f"), SliceKind::Deps, "bad.f").unwrap_err();

    // Assert
    assert!(
        matches!(
            err,
            ClaimLockError::TargetResolution {
                kind: IssueKind::Broken,
                ref detail,
                ..
            } if detail.contains("nesting depth")
        ),
        "expected scope nesting depth error on cyclic glob alias, got: {err:?}"
    );
}
