use std::borrow::Cow;
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};

use super::{
    MAX_RUST_MULTI_TARGETS, ResolvedTarget, ResolvedTargets, TargetDepths, push_rendered_target,
    push_unique_depth_target, push_unique_target, render_target_for_caller,
};
use crate::extractors::treesitter::rust_items::RustOwnItems;
use crate::extractors::treesitter::rust_scopes::{RustModScopes, RustRootScopeInfo};

#[test]
fn test_target_depths_tracks_uniform_and_per_target_depths() {
    // Arrange & Act
    let uniform = TargetDepths::from_vec(vec![2, 2, 2]);
    let mixed = TargetDepths::from_vec(vec![3, 1, 0]);
    let empty = TargetDepths::from_vec(Vec::new());

    // Assert
    assert!(matches!(uniform, TargetDepths::Uniform(2)));
    assert_eq!(uniform.depth_at(0), 2);
    assert_eq!(uniform.depth_at(2), 2);
    assert!(matches!(mixed, TargetDepths::PerTarget(_)));
    assert_eq!(mixed.depth_at(0), 3);
    assert_eq!(mixed.depth_at(1), 1);
    assert_eq!(mixed.depth_at(2), 0);
    assert!(matches!(empty, TargetDepths::Uniform(0)));
}

#[test]
fn test_push_unique_depth_target_keeps_max_depth_and_enforces_cap() {
    // Arrange
    let limit = Cell::new(false);
    let mut out = Vec::new();

    // Act: pushing the same target at a shallower then deeper depth retains the max depth
    assert!(push_unique_depth_target(
        &mut out,
        ResolvedTarget::Path(Cow::Borrowed("ext::same")),
        1,
        &limit,
    ));
    assert!(push_unique_depth_target(
        &mut out,
        ResolvedTarget::Path(Cow::Borrowed("ext::same")),
        3,
        &limit,
    ));
    assert!(push_unique_depth_target(
        &mut out,
        ResolvedTarget::Path(Cow::Borrowed("ext::same")),
        2,
        &limit,
    ));
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].1, 3);
    assert!(!limit.get());

    let mut plain = Vec::new();
    for i in 0..MAX_RUST_MULTI_TARGETS {
        assert!(push_unique_target(
            &mut plain,
            ResolvedTarget::Path(Cow::Owned(format!("ext::t{i}"))),
            &limit,
        ));
    }
    assert!(!push_unique_target(
        &mut plain,
        ResolvedTarget::Path(Cow::Borrowed("ext::overflow")),
        &limit,
    ));
    assert!(limit.get());
    assert_eq!(
        ResolvedTargets::from_vec(plain).unwrap().as_slice().len(),
        MAX_RUST_MULTI_TARGETS
    );
}

#[test]
fn test_resolved_target_local_rendering_and_import_filtering() {
    // Arrange
    let root_map = BTreeMap::new();
    let root_info = RustRootScopeInfo::default();
    let mut scopes = RustModScopes::new(&root_map, &root_info);
    scopes.push_frame(
        BTreeMap::new(),
        &BTreeSet::new(),
        RustOwnItems::default(),
        true,
    );
    let limit = Cell::new(false);
    let local_block = ResolvedTarget::Local {
        frame_idx: None,
        tail: Cow::Borrowed("helper"),
    };
    let local_mod = ResolvedTarget::Local {
        frame_idx: Some(0),
        tail: Cow::Borrowed("root_fn"),
    };
    let ext = ResolvedTarget::Path(Cow::Borrowed("ext::Thing"));

    // Act & Assert
    assert!(local_block.is_local());
    assert!(local_mod.is_local());
    assert!(!ext.is_local());
    assert_eq!(local_mod.as_pure_frame(), None);
    let owned = local_mod.to_owned_target();
    assert_eq!(ResolvedTarget::from_owned(owned), local_mod);

    assert_eq!(
        render_target_for_caller(&scopes.frames, 1, local_block.clone(), &limit).as_deref(),
        Some("helper")
    );
    assert_eq!(
        render_target_for_caller(&scopes.frames, 0, local_mod.clone(), &limit).as_deref(),
        Some("root_fn")
    );
    assert_eq!(
        render_target_for_caller(&scopes.frames, 1, local_mod.clone(), &limit).as_deref(),
        Some("super::root_fn")
    );

    let mut imports = Vec::new();
    assert!(push_rendered_target(
        &scopes.frames,
        1,
        local_mod.clone(),
        false,
        &limit,
        &mut imports
    ));
    assert!(push_rendered_target(
        &scopes.frames,
        1,
        ext,
        false,
        &limit,
        &mut imports
    ));
    assert_eq!(imports, vec![Cow::Borrowed("ext::Thing")]);

    let mut calls = Vec::new();
    assert!(push_rendered_target(
        &scopes.frames,
        1,
        local_mod,
        true,
        &limit,
        &mut calls
    ));
    assert_eq!(calls, vec![Cow::Borrowed("super::root_fn")]);
}
