use std::borrow::Cow;

use crate::extractors::languages::strip_rust_raw_ident;

use super::rust_items::RustNs;
use super::rust_local_shadows::RustLocalShadows;
use super::rust_resolve_helpers::{
    FrameQuery, FrameResolve, ResolvedTarget, ResolvedTargetRef, ResolvedTargets,
    ResolvedTargetsRef, RustUseSelectOpts, TargetDepths, has_provable_target_for_ns,
    is_rust_std_extern_prelude, push_rendered_target, push_unique_depth_target,
    select_frame_use_bindings,
};
use super::rust_scopes::{
    MAX_FRAME_CACHE_ENTRIES, MAX_SCOPE_RESOLVE_DEPTH, MAX_TRACKED_FRAMES, RustModScopes,
    mark_visited,
};

impl<'a> RustModScopes<'a> {
    pub(super) fn resolve_ident(&self, name: &str, ns: RustNs) -> Option<Cow<'a, str>> {
        self.resolve_ident_first_filtered(name, ns, None)
    }

    pub(super) fn resolve_ident_first_filtered(
        &self,
        name: &str,
        ns: RustNs,
        rust_shadows: Option<&RustLocalShadows>,
    ) -> Option<Cow<'a, str>> {
        self.resolve_ident_all_filtered(name, ns, false, rust_shadows)?
            .into_iter()
            .next()
    }

    pub(super) fn resolve_ident_all_filtered(
        &self,
        name: &str,
        ns: RustNs,
        allow_const: bool,
        rust_shadows: Option<&RustLocalShadows>,
    ) -> Option<Vec<Cow<'a, str>>> {
        self.resolve_ident_all_filtered_ex(name, ns, allow_const, rust_shadows, false)
    }

    pub(super) fn resolve_ident_calls_filtered(
        &self,
        name: &str,
        ns: RustNs,
        rust_shadows: Option<&RustLocalShadows>,
    ) -> Option<Vec<Cow<'a, str>>> {
        self.resolve_ident_all_filtered_ex(name, ns, false, rust_shadows, true)
    }

    fn resolve_ident_all_filtered_ex(
        &self,
        name: &str,
        ns: RustNs,
        allow_const: bool,
        rust_shadows: Option<&RustLocalShadows>,
        include_local: bool,
    ) -> Option<Vec<Cow<'a, str>>> {
        let (targets, depths) = self.resolve_ident_targets(name, ns, allow_const)?;
        let caller_mod = self.enclosing_mod_frame(self.frames.len() - 1);
        let mut rendered = Vec::with_capacity(targets.as_slice().len());
        for (idx, target) in targets.as_slice().iter().enumerate() {
            if rust_shadows
                .is_some_and(|s| s.is_ns_shadowed(name, ns, allow_const, depths.depth_at(idx)))
            {
                continue;
            }
            if !push_rendered_target(
                &self.frames,
                caller_mod,
                target.clone(),
                include_local,
                &self.path_limit_exceeded,
                &mut rendered,
            ) || self.has_limit_error()
            {
                return None;
            }
        }
        Some(rendered)
    }

    pub(super) fn resolve_relative_frame_alias(&self, name: &str) -> Option<(usize, usize)> {
        let (targets, depths) = self.resolve_ident_targets(name, RustNs::Type, false)?;
        targets
            .as_slice()
            .iter()
            .enumerate()
            .find_map(|(idx, t)| t.as_pure_frame().map(|f| (f, depths.depth_at(idx))))
    }

    fn resolve_ident_targets(
        &self,
        name: &str,
        ns: RustNs,
        allow_const: bool,
    ) -> Option<(ResolvedTargetsRef<'a>, TargetDepths)> {
        let norm = strip_rust_raw_ident(name);
        let cur_idx = self.frames.len().checked_sub(1)?;
        if cur_idx > 0 {
            let key = (norm.to_owned(), ns, allow_const);
            if let Some(hit) = self.frames[cur_idx].ident_cache.borrow().get(&key) {
                return hit
                    .as_ref()
                    .map(|(t, d)| (ResolvedTargetsRef::from_owned(t.clone()), d.clone()));
            }
            let computed = self.resolve_ident_targets_uncached(cur_idx, norm, ns, allow_const);
            if !self.has_limit_error() {
                let mut cache = self.frames[cur_idx].ident_cache.borrow_mut();
                if cache.len() < MAX_FRAME_CACHE_ENTRIES {
                    cache.insert(
                        key,
                        computed
                            .as_ref()
                            .map(|(t, d)| (t.to_owned_targets(), d.clone())),
                    );
                }
            }
            return computed;
        }
        self.resolve_ident_targets_uncached(0, norm, ns, allow_const)
    }

    fn resolve_ident_targets_uncached(
        &self,
        cur_idx: usize,
        norm: &str,
        ns: RustNs,
        allow_const: bool,
    ) -> Option<(ResolvedTargetsRef<'a>, TargetDepths)> {
        let mut visited = [0u64; 4];
        let query = FrameQuery::new(ns, allow_const, false);
        match self.resolve_in_frame(cur_idx, norm, query, &mut visited, 0) {
            FrameResolve::Found(targets, depths) => return Some((targets, depths)),
            FrameResolve::LocalItem(_, _) => return None,
            FrameResolve::NotFound => {}
        }
        if self.has_limit_error() {
            return None;
        }
        if cur_idx > 0 && ns == RustNs::Type {
            return self
                .resolve_root_extern_target(norm)
                .map(|target| (ResolvedTargets::One(target), TargetDepths::Uniform(0)));
        }
        None
    }

    pub(super) fn resolve_root_extern_target(&self, norm: &str) -> Option<ResolvedTargetRef<'a>> {
        let raw = self.root_externs.get(norm)?;
        if raw == "crate" {
            Some(ResolvedTarget::Frame {
                frame_idx: 0,
                is_crate_root: true,
                tail: Cow::Borrowed(""),
            })
        } else {
            Some(ResolvedTarget::Path(Cow::Borrowed(raw.as_str())))
        }
    }

    /// Resolves a Rust scoped path (such as `super::helper`, `super::super::m::f`,
    /// `crate::helper`, `self::helper`, or `alias::item`) against the active module scope stack.
    #[cfg(test)]
    pub(super) fn resolve_scoped(&self, segments: &[&str], ns: RustNs) -> Option<String> {
        self.resolve_scoped_all(segments, ns).into_iter().next()
    }

    pub(super) fn resolve_scoped_all(&self, segments: &[&str], ns: RustNs) -> Vec<String> {
        self.resolve_scoped_all_filtered_ex(segments, ns, None, false)
    }

    pub(super) fn resolve_scoped_calls_filtered(
        &self,
        segments: &[&str],
        ns: RustNs,
        rust_shadows: Option<&RustLocalShadows>,
    ) -> Vec<String> {
        self.resolve_scoped_all_filtered_ex(segments, ns, rust_shadows, true)
    }

    fn resolve_scoped_all_filtered_ex(
        &self,
        segments: &[&str],
        ns: RustNs,
        rust_shadows: Option<&RustLocalShadows>,
        include_local: bool,
    ) -> Vec<String> {
        let Some(targets) = self.resolve_scoped_targets_filtered(segments, ns, rust_shadows) else {
            return Vec::new();
        };
        let caller_mod = self.enclosing_mod_frame(self.frames.len() - 1);
        let mut rendered = Vec::with_capacity(targets.as_slice().len());
        for target in targets.as_slice() {
            if !push_rendered_target(
                &self.frames,
                caller_mod,
                target.clone(),
                include_local,
                &self.path_limit_exceeded,
                &mut rendered,
            ) || self.has_limit_error()
            {
                return Vec::new();
            }
        }
        rendered.into_iter().map(Cow::into_owned).collect()
    }

    pub(super) fn resolve_scoped_targets_filtered(
        &self,
        segments: &[&str],
        ns: RustNs,
        rust_shadows: Option<&RustLocalShadows>,
    ) -> Option<ResolvedTargetsRef<'a>> {
        let cur_idx = self.frames.len().checked_sub(1)?;
        let &first = segments.first()?;
        let direct = match first {
            "super" => {
                let ups = segments.iter().take_while(|&&s| s == "super").count();
                Some((self.ancestor_mod_frame(cur_idx, ups)?, &segments[ups..]))
            }
            "crate" => Some((0, &segments[1..])),
            "self" => Some((self.enclosing_mod_frame(cur_idx), &segments[1..])),
            _ => None,
        };
        if let Some((frame_idx, rest)) = direct {
            if rest.is_empty() {
                return Some(ResolvedTargets::One(ResolvedTarget::Frame {
                    frame_idx,
                    is_crate_root: first == "crate",
                    tail: Cow::Borrowed(""),
                }));
            }
            return self.resolve_head_targets_in_frame(frame_idx, rest, ns, false, 0);
        }
        let head_ns = if segments.len() > 1 { RustNs::Type } else { ns };
        let (raw_targets, depths) = self.resolve_ident_targets(first, head_ns, false)?;
        let targets = if let Some(shadows) = rust_shadows {
            let kept: Vec<_> = raw_targets
                .as_slice()
                .iter()
                .enumerate()
                .filter(|&(i, _)| {
                    !shadows.is_ns_shadowed(first, head_ns, false, depths.depth_at(i))
                })
                .map(|(_, t)| t.clone())
                .collect();
            ResolvedTargets::from_vec(kept)?
        } else {
            raw_targets
        };
        if segments.len() == 1 {
            return Some(targets);
        }
        self.resolve_targets_with_tail(&targets, &segments[1..], ns, false, 1)
    }

    pub(super) fn resolve_head_targets_in_frame(
        &self,
        frame_idx: usize,
        rest: &[&str],
        ns: RustNs,
        allow_const: bool,
        depth: usize,
    ) -> Option<ResolvedTargetsRef<'a>> {
        self.resolve_head_targets_in_frame_ex(frame_idx, rest, ns, allow_const, false, depth)
    }

    pub(super) fn resolve_head_targets_in_frame_ex(
        &self,
        frame_idx: usize,
        rest: &[&str],
        ns: RustNs,
        allow_const: bool,
        skip_self_prefixed: bool,
        depth: usize,
    ) -> Option<ResolvedTargetsRef<'a>> {
        if depth >= MAX_SCOPE_RESOLVE_DEPTH {
            self.overflowed.set(true);
            return None;
        }
        let &head = rest.first()?;
        let head_ns = if rest.len() > 1 { RustNs::Type } else { ns };
        let head_allow_const = rest.len() == 1 && allow_const;
        let norm_head = strip_rust_raw_ident(head);
        let targets = self.resolve_in_frame_or_root_extern(
            frame_idx,
            norm_head,
            FrameQuery::new(head_ns, head_allow_const, skip_self_prefixed),
            depth,
        )?;
        if rest.len() == 1 {
            return Some(targets);
        }
        self.resolve_targets_with_tail(&targets, &rest[1..], ns, allow_const, depth + 1)
    }

    fn resolve_in_frame(
        &self,
        frame_idx: usize,
        name: &str,
        query: FrameQuery,
        visited: &mut [u64; 4],
        depth: usize,
    ) -> FrameResolve<'a> {
        if depth >= MAX_SCOPE_RESOLVE_DEPTH || frame_idx >= MAX_TRACKED_FRAMES {
            self.overflowed.set(true);
            return FrameResolve::NotFound;
        }
        if !mark_visited(visited, frame_idx) || !self.charge_step() {
            return FrameResolve::NotFound;
        }
        let frame = &self.frames[frame_idx];
        // Items declared directly in this module or block shadow same-scope `use` (disjoint ns),
        // `extern crate`, `use super::*`, and outer blocks within the same Rust namespace.
        if frame
            .data
            .items()
            .contains_ex(name, query.ns, query.allow_const)
        {
            return FrameResolve::LocalItem(frame.is_mod.then_some(frame_idx), frame_idx + 1);
        }
        if !frame.reachable_has_imports(query.ns)
            && !frame.reachable_has_items(query.ns, query.allow_const)
        {
            return FrameResolve::NotFound;
        }
        // `extern crate` exclusively binds the Type namespace in this scope, so it wins over any
        // same-scope `use ... as name` (which must belong to Value or Macro namespace).
        if query.ns == RustNs::Type
            && let Some(target) = self.resolve_frame_extern_target(frame_idx, name)
        {
            return FrameResolve::Found(
                ResolvedTargets::One(target),
                TargetDepths::Uniform(frame_idx + 1),
            );
        }
        if !frame.data.map().is_empty() && frame.data.map().contains_key(name) {
            let (resolved, allow_ns_fallback) =
                self.resolve_frame_use_bindings(frame_idx, name, query, depth + 1);
            if self.has_limit_error() {
                return FrameResolve::NotFound;
            }
            if let Some(resolved) = resolved {
                if allow_ns_fallback {
                    return self.resolve_ns_fallback_in_frame(
                        frame_idx,
                        name,
                        query.inherited(),
                        visited,
                        depth,
                        &resolved,
                    );
                }
                return FrameResolve::Found(resolved, TargetDepths::Uniform(frame_idx + 1));
            }
        }
        let inherited = query.inherited();
        let mut local_glob_frame: Option<Option<usize>> = None;
        for &anc in &frame.glob_frames {
            match self.resolve_in_frame(anc, name, inherited, visited, depth + 1) {
                FrameResolve::Found(targets, anc_depths) => {
                    let res_depths = if query.ns == RustNs::Macro {
                        anc_depths
                    } else {
                        TargetDepths::Uniform(frame_idx + 1)
                    };
                    return FrameResolve::Found(targets, res_depths);
                }
                FrameResolve::LocalItem(owner, _) => {
                    local_glob_frame = Some(local_glob_frame.flatten().or(owner));
                }
                FrameResolve::NotFound => {}
            }
            if self.has_limit_error() {
                return FrameResolve::NotFound;
            }
        }
        if let Some(owner) = local_glob_frame {
            return FrameResolve::LocalItem(owner, frame_idx + 1);
        }
        if !frame.is_mod && frame_idx > 0 {
            return self.resolve_in_frame(frame_idx - 1, name, inherited, visited, depth + 1);
        }
        FrameResolve::NotFound
    }

    fn resolve_frame_extern_target(
        &self,
        frame_idx: usize,
        name: &str,
    ) -> Option<ResolvedTargetRef<'a>> {
        let frame = &self.frames[frame_idx];
        let ext_raw = frame.data.externs()?.get(name)?;
        if ext_raw == "crate" {
            Some(ResolvedTarget::Frame {
                frame_idx: 0,
                is_crate_root: true,
                tail: Cow::Borrowed(""),
            })
        } else {
            frame
                .data
                .borrowed_extern_str(name)
                .map(ResolvedTarget::Path)
        }
    }

    fn resolve_ns_fallback_in_frame(
        &self,
        frame_idx: usize,
        name: &str,
        inherited: FrameQuery,
        visited: &mut [u64; 4],
        depth: usize,
        resolved: &ResolvedTargetsRef<'a>,
    ) -> FrameResolve<'a> {
        let frame = &self.frames[frame_idx];
        let mut out: Vec<(ResolvedTargetRef<'a>, usize)> = resolved
            .as_slice()
            .iter()
            .cloned()
            .map(|t| (t, frame_idx + 1))
            .collect();
        let mut state = (false, false);
        let glob_depth = (inherited.ns != RustNs::Macro).then_some(frame_idx + 1);
        for &anc in &frame.glob_frames {
            let res = self.resolve_in_frame(anc, name, inherited, visited, depth + 1);
            if self.has_limit_error()
                || !self.push_inherited_fallback(res, name, glob_depth, &mut state, &mut out)
            {
                return FrameResolve::NotFound;
            }
        }
        if !frame.is_mod && frame_idx > 0 {
            let res = self.resolve_in_frame(frame_idx - 1, name, inherited, visited, depth + 1);
            if self.has_limit_error()
                || !self.push_inherited_fallback(res, name, None, &mut state, &mut out)
            {
                return FrameResolve::NotFound;
            }
        }
        let (saw_local_glob, saw_inherited) = state;
        if inherited.ns == RustNs::Type && !saw_local_glob {
            let ext = (!saw_inherited && frame_idx > 0)
                .then(|| self.resolve_root_extern_target(name))
                .flatten()
                .or_else(|| {
                    (is_rust_std_extern_prelude(name) && self.root_externs.get(name).is_none())
                        .then(|| ResolvedTarget::Path(Cow::Owned(name.to_owned())))
                });
            if let Some(target) = ext
                && !push_unique_depth_target(&mut out, target, 0, &self.path_limit_exceeded)
            {
                return FrameResolve::NotFound;
            }
        }
        let (targets, depths): (Vec<_>, Vec<_>) = out.into_iter().unzip();
        ResolvedTargets::from_vec(targets).map_or(FrameResolve::NotFound, |resolved_targets| {
            FrameResolve::Found(resolved_targets, TargetDepths::from_vec(depths))
        })
    }

    fn has_inherited_ns_source(
        &self,
        frame_idx: usize,
        name: &str,
        query: FrameQuery,
        depth: usize,
    ) -> bool {
        let frame = &self.frames[frame_idx];
        if (frame.is_mod || frame_idx == 0) && frame.glob_frames.is_empty() {
            return false;
        }
        let mut visited = [0u64; 4];
        mark_visited(&mut visited, frame_idx);
        for &anc in &frame.glob_frames {
            if !matches!(
                self.resolve_in_frame(anc, name, query, &mut visited, depth),
                FrameResolve::NotFound
            ) {
                return true;
            }
            if self.has_limit_error() {
                return false;
            }
        }
        !frame.is_mod
            && frame_idx > 0
            && !matches!(
                self.resolve_in_frame(frame_idx - 1, name, query, &mut visited, depth),
                FrameResolve::NotFound
            )
    }

    fn resolve_frame_use_bindings(
        &self,
        frame_idx: usize,
        name: &str,
        query: FrameQuery,
        depth: usize,
    ) -> (Option<ResolvedTargetsRef<'a>>, bool) {
        let frame = &self.frames[frame_idx];
        let cache_key = (name.to_owned(), query.ns, query.allow_const);
        if !query.skip_self_prefixed
            && let Some((hit, cached_fallback)) = frame.rel_cache.borrow().get(&cache_key)
        {
            return (
                hit.clone().map(ResolvedTargetsRef::from_owned),
                *cached_fallback,
            );
        }
        let enclosing_mod = self.enclosing_mod_frame(frame_idx);
        let type_q = FrameQuery::new(RustNs::Type, false, false);
        let has_external_type_source = frame.data.externs().is_some_and(|e| e.contains_key(name))
            || self.root_externs.contains_key(name)
            || frame.data.items().types.contains(name)
            || is_rust_std_extern_prelude(name)
            || self.has_inherited_ns_source(frame_idx, name, type_q, depth + 1);
        let selected = select_frame_use_bindings(
            frame,
            name,
            RustUseSelectOpts {
                frame_idx,
                enclosing_mod,
                ns: query.ns,
                allow_const: query.allow_const,
                skip_self_prefixed: query.skip_self_prefixed,
                has_external_type_source,
            },
            |raw| self.classify_inline_use_target(frame_idx, raw, query.allow_const),
        );
        if selected.is_empty() {
            return (None, false);
        }
        let has_fallback_src = if query.ns == RustNs::Type {
            has_external_type_source
        } else {
            self.has_inherited_ns_source(frame_idx, name, query.inherited(), depth + 1)
        };
        if self.has_limit_error() {
            return (None, false);
        }
        let allow_ns_fallback = has_fallback_src
            && !has_provable_target_for_ns(
                frame,
                name,
                &selected,
                frame_idx,
                enclosing_mod,
                query,
                |raw| self.classify_inline_use_target(frame_idx, raw, query.allow_const),
            );
        let computed = if selected.len() == 1
            && !self.binding_needs_resolution(frame_idx, name, selected[0])
        {
            let path = frame
                .data
                .borrowed_use_str(name, selected[0])
                .unwrap_or_else(|| Cow::Owned(selected[0].to_owned()));
            Some(ResolvedTargets::One(ResolvedTarget::Path(path)))
        } else {
            self.resolve_selected_use_targets(frame_idx, name, &selected, query, depth)
        };
        if !query.skip_self_prefixed && !self.has_limit_error() {
            let mut cache = self.frames[frame_idx].rel_cache.borrow_mut();
            if cache.len() < MAX_FRAME_CACHE_ENTRIES {
                cache.insert(
                    cache_key,
                    (
                        computed.as_ref().map(ResolvedTargetsRef::to_owned_targets),
                        allow_ns_fallback,
                    ),
                );
            }
        }
        (computed, allow_ns_fallback)
    }

    fn resolve_in_frame_or_root_extern(
        &self,
        frame_idx: usize,
        norm: &str,
        query: FrameQuery,
        depth: usize,
    ) -> Option<ResolvedTargetsRef<'a>> {
        let mut visited = [0u64; 4];
        match self.resolve_in_frame(frame_idx, norm, query, &mut visited, depth) {
            FrameResolve::Found(t, _) => Some(t),
            FrameResolve::LocalItem(_, _) => None,
            FrameResolve::NotFound => {
                (!self.has_limit_error() && frame_idx > 0 && query.ns == RustNs::Type)
                    .then(|| self.resolve_root_extern_target(norm))
                    .flatten()
                    .map(ResolvedTargets::One)
            }
        }
    }

    pub(super) fn resolve_aliased_path_targets(
        &self,
        frame_idx: usize,
        head: &str,
        rest: Option<&str>,
        query: FrameQuery,
        depth: usize,
    ) -> Option<ResolvedTargetsRef<'a>> {
        let norm_head = strip_rust_raw_ident(head);
        let head_ns = if rest.is_some() {
            RustNs::Type
        } else {
            query.ns
        };
        let head_allow_const = rest.is_none() && query.allow_const;
        let head_targets = self.resolve_in_frame_or_root_extern(
            frame_idx,
            norm_head,
            FrameQuery::new(head_ns, head_allow_const, query.skip_self_prefixed),
            depth + 1,
        )?;
        let Some(rest) = rest else {
            return Some(head_targets);
        };
        let segs: Vec<&str> = rest.split("::").collect();
        self.resolve_targets_with_tail(&head_targets, &segs, query.ns, query.allow_const, depth + 1)
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/treesitter/rust_resolve.rs"]
mod tests;
