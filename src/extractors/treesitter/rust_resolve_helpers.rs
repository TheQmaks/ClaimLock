use std::borrow::Cow;
use std::collections::BTreeSet;
use std::ops::ControlFlow;

use super::rust_items::{RustNs, join_resolved_tail};
use super::rust_scopes::{
    MAX_FRAME_CACHE_ENTRIES, MAX_SCOPE_RESOLVE_DEPTH, MAX_TRACKED_FRAMES, RustGlobKind,
    RustModScopes, RustScopeFrame, mark_visited,
};
pub(super) use super::rust_use_select::{
    FrameQuery, FrameResolve, InlineItemNs, MAX_RUST_RESOLVED_PATH_BYTES, ResolvedTarget,
    ResolvedTargetRef, ResolvedTargets, ResolvedTargetsRef, RustUseSelectOpts, TargetDepths,
    has_provable_target_for_ns, is_pure_relative_mod_alias, is_pure_super_chain,
    is_rust_std_extern_prelude, push_rendered_target, push_unique_depth_target, push_unique_target,
    select_frame_use_bindings,
};
#[cfg(test)]
pub(super) use super::rust_use_select::{MAX_RUST_MULTI_TARGETS, is_self_prefixed_in_frame};
use crate::extractors::languages::strip_rust_raw_ident;

#[cfg(test)]
#[path = "../../../tests/unit/extractors/treesitter/rust_resolve_helpers.rs"]
mod tests;

impl<'a> RustModScopes<'a> {
    pub(super) fn has_local_item(&self, name: &str, ns: RustNs) -> bool {
        self.has_local_item_ex(name, ns, false)
    }

    pub(super) fn has_local_item_ex(&self, name: &str, ns: RustNs, allow_const: bool) -> bool {
        let norm = strip_rust_raw_ident(name);
        let Some(cur_idx) = self.frames.len().checked_sub(1) else {
            return false;
        };
        self.has_local_item_in_frame(cur_idx, norm, ns, allow_const)
    }

    pub(super) fn walk_reachable_frames(
        &self,
        start_idx: usize,
        mut visit: impl FnMut(&RustScopeFrame<'a>) -> ControlFlow<()>,
    ) {
        if start_idx >= MAX_TRACKED_FRAMES {
            self.overflowed.set(true);
            return;
        }
        let mut visited = [0u64; 4];
        let mut stack = [0usize; MAX_TRACKED_FRAMES];
        let mut sp = 0usize;
        if mark_visited(&mut visited, start_idx) {
            stack[sp] = start_idx;
            sp += 1;
        }
        while sp > 0 {
            sp -= 1;
            let idx = stack[sp];
            if !self.charge_step() {
                return;
            }
            let frame = &self.frames[idx];
            if visit(frame).is_break() {
                return;
            }
            if !frame.is_mod && idx > 0 {
                let parent = idx - 1;
                if mark_visited(&mut visited, parent) {
                    stack[sp] = parent;
                    sp += 1;
                }
            }
            for &anc in &frame.glob_frames {
                if anc >= MAX_TRACKED_FRAMES {
                    self.overflowed.set(true);
                    return;
                }
                if mark_visited(&mut visited, anc) {
                    stack[sp] = anc;
                    sp += 1;
                }
            }
        }
    }

    pub(super) fn has_local_item_in_frame(
        &self,
        start_idx: usize,
        norm: &str,
        ns: RustNs,
        allow_const: bool,
    ) -> bool {
        if ns == RustNs::Macro {
            return false;
        }
        let Some(start_frame) = self.frames.get(start_idx) else {
            return false;
        };
        if !start_frame.reachable_has_items(ns, allow_const) {
            return false;
        }
        if start_idx == 0 {
            return start_frame.data.items().contains_ex(norm, ns, allow_const);
        }
        let key = (norm.to_owned(), ns, allow_const);
        if let Some(&hit) = start_frame.local_item_cache.borrow().get(&key) {
            return hit;
        }
        let mut found = false;
        self.walk_reachable_frames(start_idx, |frame| {
            if frame.data.items().contains_ex(norm, ns, allow_const) {
                found = true;
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        });
        if !self.has_limit_error() {
            let mut cache = start_frame.local_item_cache.borrow_mut();
            if cache.len() < MAX_FRAME_CACHE_ENTRIES {
                cache.insert(key, found);
            }
        }
        found
    }

    pub(super) fn binding_needs_resolution(&self, frame_idx: usize, name: &str, raw: &str) -> bool {
        if is_pure_relative_mod_alias(raw)
            || raw.starts_with("super::")
            || raw.starts_with("crate::")
            || raw.starts_with("self::")
        {
            return true;
        }
        if raw.starts_with("::") || raw.is_empty() {
            return false;
        }
        let head = match raw.split_once("::") {
            Some((h, _)) if !h.is_empty() => h,
            None if raw != name => raw,
            _ => return false,
        };
        if frame_idx > 0 {
            return true;
        }
        let frame = &self.frames[0];
        frame.data.map().contains_key(head)
            || frame.data.externs().is_some_and(|e| e.contains_key(head))
    }

    pub(super) fn resolve_single_binding(
        &self,
        frame_idx: usize,
        name: &str,
        raw: &str,
        ns: RustNs,
        allow_const: bool,
        depth: usize,
    ) -> Option<ResolvedTargetsRef<'a>> {
        if depth >= MAX_SCOPE_RESOLVE_DEPTH {
            self.overflowed.set(true);
            return None;
        }
        if raw == "crate" {
            return Some(ResolvedTargets::One(ResolvedTarget::Frame {
                frame_idx: 0,
                is_crate_root: true,
                tail: Cow::Borrowed(""),
            }));
        }
        if raw == "self" {
            return Some(ResolvedTargets::One(ResolvedTarget::Frame {
                frame_idx: self.enclosing_mod_frame(frame_idx),
                is_crate_root: false,
                tail: Cow::Borrowed(""),
            }));
        }
        if is_pure_super_chain(raw) {
            let ups = raw.split("::").count();
            let anc_idx = self.ancestor_mod_frame(frame_idx, ups)?;
            return Some(ResolvedTargets::One(ResolvedTarget::Frame {
                frame_idx: anc_idx,
                is_crate_root: false,
                tail: Cow::Borrowed(""),
            }));
        }
        if raw.starts_with("super::") || raw.starts_with("crate::") || raw.starts_with("self::") {
            return self.resolve_relative_path_targets(
                frame_idx,
                name,
                raw,
                ns,
                allow_const,
                depth,
            );
        }
        if raw.starts_with("::") || raw.is_empty() {
            return None;
        }
        let (head, rest) = match raw.split_once("::") {
            Some((head, rest)) if !head.is_empty() => (head, Some(rest)),
            None if raw != name => (raw, None),
            _ => return None,
        };
        if frame_idx == 0 {
            let frame = &self.frames[0];
            if !frame.data.map().contains_key(head)
                && !frame.data.externs().is_some_and(|e| e.contains_key(head))
            {
                return None;
            }
        }
        let query = FrameQuery::new(ns, allow_const, rest.is_some() && head == name);
        self.resolve_aliased_path_targets(frame_idx, head, rest, query, depth)
    }

    fn resolve_relative_path_targets(
        &self,
        frame_idx: usize,
        name: &str,
        raw: &str,
        ns: RustNs,
        allow_const: bool,
        depth: usize,
    ) -> Option<ResolvedTargetsRef<'a>> {
        if raw.starts_with("super::") {
            let mut rest = raw;
            let mut ups = 0usize;
            while let Some(after) = rest.strip_prefix("super::") {
                ups += 1;
                rest = after;
            }
            let anc_idx = self.ancestor_mod_frame(frame_idx, ups)?;
            let segs: Vec<&str> = rest.split("::").collect();
            if let Some(found) =
                self.resolve_head_targets_in_frame(anc_idx, &segs, ns, allow_const, depth + 1)
            {
                return Some(found);
            }
            if self.has_limit_error() {
                return None;
            }
            return Some(ResolvedTargets::One(ResolvedTarget::Frame {
                frame_idx: anc_idx,
                is_crate_root: false,
                tail: Cow::Owned(rest.to_owned()),
            }));
        }
        if let Some(rest) = raw.strip_prefix("crate::") {
            let segs: Vec<&str> = rest.split("::").collect();
            let same_head = frame_idx == 0 && segs.first().copied() == Some(name);
            if !same_head || segs.len() > 1 {
                return self.resolve_head_targets_in_frame_ex(
                    0,
                    &segs,
                    ns,
                    allow_const,
                    same_head,
                    depth + 1,
                );
            }
        }
        if let Some(rest) = raw.strip_prefix("self::") {
            let mod_idx = self.enclosing_mod_frame(frame_idx);
            let segs: Vec<&str> = rest.split("::").collect();
            let same_head = mod_idx == frame_idx && segs.first().copied() == Some(name);
            if !same_head || segs.len() > 1 {
                if let Some(found) = self.resolve_head_targets_in_frame_ex(
                    mod_idx,
                    &segs,
                    ns,
                    allow_const,
                    same_head,
                    depth + 1,
                ) {
                    return Some(found);
                }
                if self.has_limit_error() {
                    return None;
                }
            }
            return Some(ResolvedTargets::One(ResolvedTarget::Frame {
                frame_idx: mod_idx,
                is_crate_root: false,
                tail: Cow::Owned(rest.to_owned()),
            }));
        }
        None
    }

    pub(super) fn join_segments_checked(&self, segs: &[&str]) -> Option<String> {
        let total = segs.iter().enumerate().fold(0usize, |acc, (idx, s)| {
            acc.saturating_add(s.len())
                .saturating_add(if idx > 0 { 2 } else { 0 })
        });
        if total > MAX_RUST_RESOLVED_PATH_BYTES {
            self.path_limit_exceeded.set(true);
            return None;
        }
        Some(segs.join("::"))
    }

    pub(super) fn join_resolved_tail_checked(&self, canon: &str, tail: &[&str]) -> Option<String> {
        let total = canon
            .len()
            .saturating_add(tail.iter().fold(0usize, |acc, s| {
                acc.saturating_add(s.len().saturating_add(2))
            }));
        if total > MAX_RUST_RESOLVED_PATH_BYTES {
            self.path_limit_exceeded.set(true);
            return None;
        }
        Some(join_resolved_tail(canon, tail))
    }

    /// Resolves an aliased relative-root scoped path (e.g. `parent::MyType`, `gp::helper`,
    /// `my_crate::helper`) ONLY when the target inside that module frame actually resolves to
    /// an imported item (avoiding false `import:self::m::hi` on local submodules).
    pub(super) fn resolve_scoped_imported_targets(
        &self,
        segments: &[&str],
        ns: RustNs,
    ) -> Vec<String> {
        let Some(&first) = segments.first() else {
            return Vec::new();
        };
        if segments.len() < 2 {
            return Vec::new();
        }
        let Some((frame_idx, _)) = self.resolve_relative_frame_alias(first) else {
            return Vec::new();
        };
        let Some(targets) =
            self.resolve_head_targets_in_frame(frame_idx, &segments[1..], ns, false, 1)
        else {
            return Vec::new();
        };
        let mut out = Vec::with_capacity(targets.as_slice().len());
        for target in targets.as_slice() {
            if let ResolvedTarget::Path(p) = target {
                let owned = p.as_ref().to_owned();
                if !out.contains(&owned) {
                    out.push(owned);
                }
            }
        }
        out
    }

    #[cfg(test)]
    pub(super) fn resolve_relative_import(&self, raw_imp: &str) -> Option<String> {
        self.resolve_relative_imports(raw_imp).into_iter().next()
    }

    /// Resolves an explicit relative or aliased `use` import (e.g. `super::helper`,
    /// `crate::sub::item`, `self::helper`, `parent::helper`, `col::VecDeque`, or glob
    /// `alias::*` / `super::alias::*`) declared in the current frame into canonical target paths.
    pub(super) fn resolve_relative_imports(&self, raw_imp: &str) -> Vec<String> {
        if let Some(prefix) = raw_imp.strip_suffix("::*") {
            return self.resolve_glob_imports(prefix, raw_imp);
        }
        let Some(cur_idx) = self.frames.len().checked_sub(1) else {
            return Vec::new();
        };
        let segs: Vec<&str> = raw_imp.split("::").collect();
        let Some(&first) = segs.first() else {
            return Vec::new();
        };
        let namespaces = [RustNs::Value, RustNs::Type, RustNs::Macro];
        let mut out = Vec::new();
        let mut push_all = |items: Vec<String>| {
            for item in items {
                if item != raw_imp && !out.contains(&item) {
                    out.push(item);
                }
            }
        };
        if matches!(first, "super" | "crate" | "self") {
            if cur_idx == 0 && first == "super" {
                return Vec::new();
            }
            for ns in namespaces {
                if self.has_limit_error() {
                    return Vec::new();
                }
                push_all(self.resolve_scoped_all(&segs, ns));
            }
        } else if segs.len() >= 2 && self.resolve_relative_frame_alias(first).is_some() {
            for ns in namespaces {
                if self.has_limit_error() {
                    return Vec::new();
                }
                push_all(self.resolve_scoped_imported_targets(&segs, ns));
            }
        } else if segs.len() >= 2 && !first.is_empty() && !self.has_limit_error() {
            push_all(self.resolve_scoped_all(&segs, RustNs::Type));
        }
        out
    }

    fn resolve_glob_imports(&self, raw_prefix: &str, raw_imp: &str) -> Vec<String> {
        if raw_prefix.is_empty() || raw_prefix.starts_with("::") {
            return Vec::new();
        }
        let Some(cur_idx) = self.frames.len().checked_sub(1) else {
            return Vec::new();
        };
        let segs: Vec<&str> = raw_prefix.split("::").collect();
        let Some(&first) = segs.first() else {
            return Vec::new();
        };
        if first.is_empty() || (cur_idx == 0 && first == "super") {
            return Vec::new();
        }
        let resolved = self.resolve_scoped_all(&segs, RustNs::Type);
        if self.has_limit_error() {
            return Vec::new();
        }
        let mut out = Vec::with_capacity(resolved.len());
        for target in resolved {
            if target.len().saturating_add(3) > MAX_RUST_RESOLVED_PATH_BYTES {
                self.path_limit_exceeded.set(true);
                return Vec::new();
            }
            let canon = format!("{target}::*");
            if canon != raw_imp && !out.contains(&canon) {
                out.push(canon);
            }
        }
        out
    }

    fn canonicalize_external_globs(&self, pending: &[&str]) -> Vec<String> {
        let mut out = Vec::with_capacity(pending.len());
        for &imp in pending {
            if self.has_limit_error() {
                return Vec::new();
            }
            let Some(raw_prefix) = imp.strip_suffix("::*") else {
                continue;
            };
            if raw_prefix.is_empty() || raw_prefix.starts_with("::") {
                if !out.iter().any(|existing| existing == imp) {
                    out.push(imp.to_owned());
                }
                continue;
            }
            let segs: Vec<&str> = raw_prefix.split("::").collect();
            let resolved = self.resolve_scoped_all(&segs, RustNs::Type);
            if self.has_limit_error() {
                return Vec::new();
            }
            if resolved.is_empty() {
                if !out.iter().any(|existing| existing == imp) {
                    out.push(imp.to_owned());
                }
                continue;
            }
            for target in resolved {
                if target.len().saturating_add(3) > MAX_RUST_RESOLVED_PATH_BYTES {
                    self.path_limit_exceeded.set(true);
                    return Vec::new();
                }
                let canon = format!("{target}::*");
                if !out.contains(&canon) {
                    out.push(canon);
                }
            }
        }
        out
    }

    pub(super) fn resolve_pushed_frame_globs(
        &mut self,
        enclosing_mod: usize,
        is_mod: bool,
        raw_globs: &[&str],
    ) {
        let new_idx = self.frames.len() - 1;
        let mut pending: Vec<&str> = raw_globs.to_vec();
        let mut resolved_frames: Vec<usize> = Vec::new();
        loop {
            let prev_len = resolved_frames.len();
            let mut next_pending = Vec::new();
            for imp in pending {
                if self.has_limit_error() || !self.charge_step() {
                    return;
                }
                match self.classify_glob_in_top_frame(new_idx, enclosing_mod, is_mod, imp) {
                    RustGlobKind::None => {}
                    RustGlobKind::Ancestor(target) => {
                        if target != new_idx && !resolved_frames.contains(&target) {
                            resolved_frames.push(target);
                        }
                    }
                    RustGlobKind::External => next_pending.push(imp),
                }
            }
            if resolved_frames.len() == prev_len {
                let external_globs = self.canonicalize_external_globs(&next_pending);
                let frame = &mut self.frames[new_idx];
                frame.external_globs = external_globs;
                frame.clear_caches();
                return;
            }
            let mut extra_flags = 0u8;
            for &anc in &resolved_frames[prev_len..] {
                extra_flags |= self.frames[anc].reachable_flags;
            }
            let frame = &mut self.frames[new_idx];
            frame.glob_frames.clone_from(&resolved_frames);
            frame.reachable_flags |= extra_flags;
            frame.clear_caches();
            if next_pending.is_empty() {
                return;
            }
            pending = next_pending;
        }
    }

    fn classify_glob_in_top_frame(
        &self,
        new_idx: usize,
        enclosing_mod: usize,
        is_mod: bool,
        imp: &str,
    ) -> RustGlobKind {
        let Some(raw_prefix) = imp.strip_suffix("::*") else {
            return RustGlobKind::None;
        };
        if raw_prefix == "crate" || raw_prefix == "::crate" {
            return if new_idx > 0 {
                RustGlobKind::Ancestor(0)
            } else {
                RustGlobKind::None
            };
        }
        if raw_prefix == "self" {
            return if is_mod {
                RustGlobKind::None
            } else {
                RustGlobKind::Ancestor(enclosing_mod)
            };
        }
        if is_pure_super_chain(raw_prefix) {
            let ups = raw_prefix.split("::").count();
            return match self.ancestor_mod_frame(new_idx, ups) {
                Some(anc) => RustGlobKind::Ancestor(anc),
                None => RustGlobKind::External,
            };
        }
        if raw_prefix.is_empty() || raw_prefix.starts_with("::") {
            return RustGlobKind::External;
        }
        let segs: Vec<&str> = raw_prefix.split("::").collect();
        if let Some(targets) = self.resolve_scoped_targets_filtered(&segs, RustNs::Type, None)
            && let Some(target_idx) = targets
                .as_slice()
                .iter()
                .find_map(ResolvedTarget::as_pure_frame)
        {
            if target_idx == new_idx {
                return RustGlobKind::None;
            }
            return RustGlobKind::Ancestor(target_idx);
        }
        RustGlobKind::External
    }

    pub(super) fn compute_has_active_external_globs(&self) -> bool {
        let Some(cur_idx) = self.frames.len().checked_sub(1) else {
            return false;
        };
        let mut found = false;
        self.walk_reachable_frames(cur_idx, |frame| {
            if !frame.external_globs.is_empty() && !frame.globs_emitted.get() {
                found = true;
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        });
        found
    }

    /// Collects all un-emitted active external glob imports (`foo::*`) visible from the current
    /// frame, marking each visited frame emitted so globs are inserted once.
    pub(super) fn collect_active_external_globs(&self, out: &mut BTreeSet<String>) {
        let Some(cur_idx) = self.frames.len().checked_sub(1) else {
            return;
        };
        self.walk_reachable_frames(cur_idx, |frame| {
            if !frame.external_globs.is_empty() && !frame.globs_emitted.get() {
                frame.globs_emitted.set(true);
                for glob in &frame.external_globs {
                    out.insert(format!("import:{glob}"));
                }
            }
            ControlFlow::Continue(())
        });
        if !self.has_limit_error() {
            self.active_ext_globs_cache.set(Some(false));
        }
    }

    pub(super) fn push_inherited_fallback(
        &self,
        res: FrameResolve<'a>,
        name: &str,
        override_depth: Option<usize>,
        state: &mut (bool, bool),
        out: &mut Vec<(ResolvedTargetRef<'a>, usize)>,
    ) -> bool {
        match res {
            FrameResolve::Found(targets, depths) => {
                state.1 = true;
                for (idx, t) in targets.as_slice().iter().enumerate() {
                    let d = override_depth.unwrap_or_else(|| depths.depth_at(idx));
                    if !push_unique_depth_target(out, t.clone(), d, &self.path_limit_exceeded) {
                        return false;
                    }
                }
                true
            }
            FrameResolve::LocalItem(mod_frame, item_depth) => {
                state.0 = true;
                let target = ResolvedTarget::Local {
                    frame_idx: mod_frame,
                    tail: Cow::Owned(name.to_owned()),
                };
                let d = override_depth.unwrap_or(item_depth);
                push_unique_depth_target(out, target, d, &self.path_limit_exceeded)
            }
            FrameResolve::NotFound => true,
        }
    }

    pub(super) fn resolve_selected_use_targets(
        &self,
        frame_idx: usize,
        name: &str,
        selected: &[&str],
        query: FrameQuery,
        depth: usize,
    ) -> Option<ResolvedTargetsRef<'a>> {
        let frame = &self.frames[frame_idx];
        let mut out: Vec<ResolvedTargetRef<'a>> = Vec::with_capacity(selected.len());
        for &raw in selected {
            if let Some(targets) = self.resolve_single_binding(
                frame_idx,
                name,
                raw,
                query.ns,
                query.allow_const,
                depth,
            ) {
                for target in targets.as_slice() {
                    if !push_unique_target(&mut out, target.clone(), &self.path_limit_exceeded) {
                        return None;
                    }
                }
            } else if self.has_limit_error() {
                return None;
            } else {
                let fallback = frame
                    .data
                    .borrowed_use_str(name, raw)
                    .unwrap_or_else(|| Cow::Owned(raw.to_owned()));
                if !push_unique_target(
                    &mut out,
                    ResolvedTarget::Path(fallback),
                    &self.path_limit_exceeded,
                ) {
                    return None;
                }
            }
        }
        ResolvedTargets::from_vec(out)
    }
}
