use std::borrow::Cow;
use std::cell::Cell;

use super::{
    MAX_RUST_MULTI_TARGETS, ResolvedTarget, ResolvedTargets, is_pure_relative_mod_alias,
    is_pure_super_chain, is_self_prefixed_in_frame, push_unique_target,
};

#[test]
fn test_rust_resolve_helpers_classify_self_prefixed_and_relative_mod_aliases() {
    // Arrange & Act & Assert
    assert!(is_pure_super_chain("super"));
    assert!(is_pure_super_chain("super::super"));
    assert!(!is_pure_super_chain("super::foo"));
    assert!(!is_pure_super_chain(""));

    assert!(is_pure_relative_mod_alias("crate"));
    assert!(is_pure_relative_mod_alias("self"));
    assert!(is_pure_relative_mod_alias("super::super"));
    assert!(!is_pure_relative_mod_alias("crate::foo"));

    assert!(is_self_prefixed_in_frame("x", "x::mem::drop", 0, 0));
    assert!(is_self_prefixed_in_frame("x", "self::x::mem::drop", 1, 1));
    assert!(is_self_prefixed_in_frame("x", "crate::x::mem::drop", 0, 0));
    assert!(!is_self_prefixed_in_frame("x", "x", 0, 0));
    assert!(!is_self_prefixed_in_frame("x", "ext::my_fn", 0, 0));
    assert!(!is_self_prefixed_in_frame("x", "crate::x::my_fn", 1, 1));
}

#[test]
fn test_push_unique_target_deduplicates_and_enforces_multi_target_cap() {
    // Arrange
    let limit = Cell::new(false);
    let mut out = Vec::new();

    // Act: duplicate pushes deduplicate without tripping the cap
    for _ in 0..5 {
        assert!(push_unique_target(
            &mut out,
            ResolvedTarget::Path(Cow::Borrowed("ext::same")),
            &limit,
        ));
    }
    assert_eq!(out.len(), 1);
    assert!(!limit.get());

    // Fill up to MAX_RUST_MULTI_TARGETS, then exceed by 1
    for i in 1..MAX_RUST_MULTI_TARGETS {
        assert!(push_unique_target(
            &mut out,
            ResolvedTarget::Path(Cow::Owned(format!("ext::t{i}"))),
            &limit,
        ));
    }
    assert!(!limit.get());
    let overflowed = !push_unique_target(
        &mut out,
        ResolvedTarget::Path(Cow::Borrowed("ext::too_many")),
        &limit,
    );

    // Assert
    assert!(overflowed);
    assert!(limit.get());
    assert_eq!(out.len(), MAX_RUST_MULTI_TARGETS);
    let wrapped = ResolvedTargets::from_vec(out).unwrap();
    assert_eq!(wrapped.as_slice().len(), MAX_RUST_MULTI_TARGETS);
}

#[test]
fn test_walk_reachable_frames_28_nested_mods_dense_ancestor_globs_retains_root_glob() {
    // Arrange (Pass 42 #3): 28 nested mods where every `m_k` globs `m1..m_{k-1}` and `m10` globs
    // crate root (`use ext::*;`). Marking visited BEFORE pushing ensures frame 0 is never dropped.
    use std::fmt::Write as _;

    use crate::extractors::languages::{LanguageId, parse_source};
    use crate::extractors::treesitter::{ParsedSource, extract_from_tree_cached};
    use crate::models::SliceKind;

    let mut src = String::from("use ext::*;\n");
    for k in 1..=28usize {
        writeln!(src, "pub mod m{k} {{").unwrap();
        if k == 10 {
            let ups = vec!["super"; k].join("::");
            writeln!(src, "    use {ups} as z_root;").unwrap();
            writeln!(src, "    use z_root::*;").unwrap();
        }
        for j in 1..k {
            let ups = vec!["super"; k - j].join("::");
            writeln!(src, "    use {ups} as a{j:02};").unwrap();
            writeln!(src, "    use a{j:02}::*;").unwrap();
        }
    }
    src.push_str("    pub fn target() { secret(); }\n");
    for _ in 1..=28usize {
        src.push_str("}\n");
    }

    let sel = format!(
        "{}.target",
        (1..=28)
            .map(|k| format!("m{k}"))
            .collect::<Vec<_>>()
            .join(".")
    );
    let parsed = ParsedSource::new(
        LanguageId::Rust,
        src.clone(),
        parse_source(LanguageId::Rust, &src).unwrap(),
    );

    // Act
    let deps = extract_from_tree_cached(&parsed, Some(&sel), SliceKind::Deps, &sel)
        .unwrap()
        .canonical;

    // Assert
    assert!(
        deps.contains("call:secret") && deps.contains("import:ext::*"),
        "expected crate-root glob to remain reachable across 28 dense mods; got: {deps:?}"
    );
}

#[test]
fn test_rust_pass44_inline_mod_scan_4k_2k_is_linear_and_charges_budget() {
    use std::fmt::Write as _;
    use std::time::{Duration, Instant};

    use crate::extractors::languages::{LanguageId, parse_source};
    use crate::extractors::treesitter::cache::ExtractionBudget;
    use crate::extractors::treesitter::rust_scopes::RustModScopes;
    use crate::extractors::treesitter::{ParsedSource, extract_from_tree_cached};
    use crate::models::SliceKind;

    // Arrange (Pass 44 #4): self_pref_4k_fn_2k must use O(1) indexed inline mod lookup instead of
    // O(M*N) child scans, and inspecting an un-entered inline module must charge ExtractionBudget.
    let mut src = String::from("mod target {}\n");
    for i in 0..4_000usize {
        writeln!(src, "pub fn f_{i}() {{}}").unwrap();
    }
    for i in 0..2_000usize {
        writeln!(src, "use crate::target::k_{i} as k_{i};").unwrap();
        writeln!(src, "use k_{i}::sub as k_{i};").unwrap();
    }
    src.push_str("pub fn run() {\n");
    for i in 0..2_000usize {
        writeln!(src, "    k_{i}();").unwrap();
    }
    src.push_str("}\n");
    let parsed = ParsedSource::new(
        LanguageId::Rust,
        src.clone(),
        parse_source(LanguageId::Rust, &src).unwrap(),
    );

    // Act
    let start = Instant::now();
    let deps = extract_from_tree_cached(&parsed, Some("run"), SliceKind::Deps, "run")
        .unwrap()
        .canonical;
    let elapsed = start.elapsed();

    // Assert: linear-time execution (release <100ms, debug generous)
    let time_cap = if cfg!(debug_assertions) {
        Duration::from_secs(2)
    } else {
        Duration::from_millis(100)
    };
    assert!(
        elapsed < time_cap,
        "self_pref_4k_fn_2k took {elapsed:?} (cap {time_cap:?})"
    );
    assert!(deps.contains("call:crate::target::k_0::sub"));

    // Arrange: un-entered inline module with 200 `use` imports under a tight 50-visit budget
    let mut mod_src = String::from("mod hidden {\n");
    for i in 0..200usize {
        writeln!(mod_src, "    use ext::u{i};").unwrap();
    }
    mod_src.push_str("    pub fn target() {}\n}\n");
    let mod_parsed = ParsedSource::new(
        LanguageId::Rust,
        mod_src.clone(),
        parse_source(LanguageId::Rust, &mod_src).unwrap(),
    );
    let imports = mod_parsed.imports();
    let mut scopes = RustModScopes::new(&imports.rust_root.use_map, &imports.rust_root);
    scopes.parsed = Some(&mod_parsed);
    scopes.frames[0].mod_path = Some(Vec::new());
    let mut tight = ExtractionBudget::with_limits(50, 64 * 1024);

    // Act
    let _ = scopes.classify_inline_use_target(0, "crate::hidden::target", false);
    let err = scopes
        .sync_budget_and_limits(&mut tight, "main.rs#run")
        .unwrap_err();

    // Assert
    assert!(
        err.to_string().contains("node visits"),
        "expected un-entered inline mod inspection to trip visit budget, got: {err}"
    );
}

#[test]
fn test_rust_pass45_h13_aliased_external_glob_chain_and_cycle_bounded() {
    use crate::errors::ClaimLockError;
    use crate::extractors::languages::{LanguageId, parse_source};
    use crate::extractors::treesitter::{ParsedSource, extract_from_tree_cached};
    use crate::models::{IssueKind, SliceKind};

    // Arrange (#13): multi-hop alias glob + cyclic alias glob must resolve and fail closed
    let chain_src = concat!(
        "use v1::a as a1;\n",
        "use a1::b as a2;\n",
        "use a2::*;\n",
        "pub fn run() { helper(); }\n",
    );
    let cycle_src = concat!(
        "use a as b;\n",
        "use b as a;\n",
        "use a::*;\n",
        "pub fn run() { helper(); }\n",
    );
    let chain_parsed = ParsedSource::new(
        LanguageId::Rust,
        chain_src.to_owned(),
        parse_source(LanguageId::Rust, chain_src).unwrap(),
    );
    let cycle_parsed = ParsedSource::new(
        LanguageId::Rust,
        cycle_src.to_owned(),
        parse_source(LanguageId::Rust, cycle_src).unwrap(),
    );

    // Act
    let chain_deps = extract_from_tree_cached(&chain_parsed, Some("run"), SliceKind::Deps, "run")
        .unwrap()
        .canonical;
    let cycle_err =
        extract_from_tree_cached(&cycle_parsed, Some("run"), SliceKind::Deps, "run").unwrap_err();

    // Assert
    assert!(
        chain_deps.contains("import:v1::a::b::*"),
        "chain_deps={chain_deps:?}"
    );
    assert!(
        matches!(
            cycle_err,
            ClaimLockError::TargetResolution {
                kind: IssueKind::Broken,
                ref detail,
                ..
            } if detail.contains("extraction budget") || detail.contains("nesting depth")
        ),
        "expected fail-closed cycle error, got: {cycle_err:?}"
    );
}
