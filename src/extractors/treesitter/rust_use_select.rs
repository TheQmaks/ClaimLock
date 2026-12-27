use std::borrow::Cow;
use std::ops::ControlFlow;

use super::ParsedSource;
use super::rust_items::{RustNs, cached_rust_container_scan};
#[cfg(test)]
pub(super) use super::rust_resolve_targets::MAX_RUST_MULTI_TARGETS;
pub(super) use super::rust_resolve_targets::{
    FrameQuery, FrameResolve, MAX_RUST_RESOLVED_PATH_BYTES, ResolvedTarget, ResolvedTargetRef,
    ResolvedTargets, ResolvedTargetsRef, TargetDepths, push_rendered_target,
    push_unique_depth_target, push_unique_target,
};
use super::rust_scopes::{
    MAX_FRAME_CACHE_ENTRIES, MAX_RUST_MOD_NESTING_DEPTH, MAX_TRACKED_FRAMES, RustModScopes,
    RustScopeFrame, cached_rust_scope_container, scope_container_entry_count,
};
use crate::errors::ClaimLockError;
use crate::extractors::languages::strip_rust_raw_ident;

pub(super) fn is_pure_super_chain(raw: &str) -> bool {
    !raw.is_empty() && raw.split("::").all(|seg| seg == "super")
}

pub(super) fn is_pure_relative_mod_alias(raw: &str) -> bool {
    raw == "crate" || raw == "self" || is_pure_super_chain(raw)
}

pub(super) fn is_rust_std_extern_prelude(name: &str) -> bool {
    matches!(name, "std" | "core" | "alloc" | "proc_macro" | "test")
}

pub(super) fn is_self_prefixed_in_frame(
    name: &str,
    raw: &str,
    frame_idx: usize,
    enclosing_mod: usize,
) -> bool {
    let starts_with_self = |s: &str| {
        s.starts_with(name) && s.as_bytes().get(name.len()..name.len() + 2) == Some(b"::")
    };
    if starts_with_self(raw) {
        return true;
    }
    if frame_idx == enclosing_mod
        && let Some(rest) = raw.strip_prefix("self::")
        && starts_with_self(rest)
    {
        return true;
    }
    if frame_idx == 0
        && let Some(rest) = raw.strip_prefix("crate::")
        && starts_with_self(rest)
    {
        return true;
    }
    false
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum InlineItemNs {
    Unknown,
    ValueOnly,
    TypeOnly,
    TypeAndValue,
}

#[derive(Clone, Copy)]
pub(super) struct RustUseSelectOpts {
    pub(super) frame_idx: usize,
    pub(super) enclosing_mod: usize,
    pub(super) ns: RustNs,
    pub(super) allow_const: bool,
    pub(super) skip_self_prefixed: bool,
    pub(super) has_external_type_source: bool,
}

fn local_item_name_in_frame(
    raw: &str,
    frame_idx: usize,
    enclosing_mod: usize,
    allow_bare: bool,
) -> Option<&str> {
    if allow_bare && !raw.contains("::") {
        return Some(raw);
    }
    if frame_idx == enclosing_mod
        && let Some(rest) = raw.strip_prefix("self::")
        && !rest.contains("::")
    {
        return Some(rest);
    }
    if frame_idx == 0
        && let Some(rest) = raw.strip_prefix("crate::")
        && !rest.contains("::")
    {
        return Some(rest);
    }
    None
}

fn is_local_type_only(
    frame: &RustScopeFrame<'_>,
    raw: &str,
    frame_idx: usize,
    enclosing_mod: usize,
) -> bool {
    if !frame.glob_frames.is_empty() || !frame.external_globs.is_empty() {
        return false;
    }
    let Some(local) = local_item_name_in_frame(raw, frame_idx, enclosing_mod, true) else {
        return false;
    };
    if frame.data.map().contains_key(local) {
        return false;
    }
    let items = frame.data.items();
    items.types.contains(local) && !items.values.contains(local)
}

fn is_local_value_only(
    frame: &RustScopeFrame<'_>,
    raw: &str,
    frame_idx: usize,
    enclosing_mod: usize,
    allow_const: bool,
) -> bool {
    if !frame.glob_frames.is_empty() || !frame.external_globs.is_empty() {
        return false;
    }
    // Only explicit `self::` / `crate::` can prove a binding is local value-only; bare `use foo as s;`
    // in Rust 2018+ may import an extern-prelude or `root_externs` crate in Type ns alongside `fn foo()`.
    let Some(local) = local_item_name_in_frame(raw, frame_idx, enclosing_mod, false) else {
        return false;
    };
    if frame.data.map().contains_key(local)
        || frame.data.externs().is_some_and(|e| e.contains_key(local))
    {
        return false;
    }
    let items = frame.data.items();
    items.values.contains(local) && !items.contains_ex(local, RustNs::Type, allow_const)
}

/// Filters direct `use` bindings for `name` in `frame` by statically provable Rust namespace
/// rules, retaining all distinct ambiguous external candidates without overwriting across namespaces.
pub(super) fn select_frame_use_bindings<'f>(
    frame: &'f RustScopeFrame<'_>,
    name: &str,
    opts: RustUseSelectOpts,
    mut classify_inline: impl FnMut(&str) -> InlineItemNs,
) -> Vec<&'f str> {
    let Some(first) = frame.data.map().get(name).map(String::as_str) else {
        return Vec::new();
    };
    let extras = frame.data.extra_uses(name);
    let mut all: Vec<&'f str> = Vec::with_capacity(1 + extras.len());
    all.push(first);
    for extra in extras {
        all.push(extra.as_str());
    }
    let mut inline_ns: Vec<Option<InlineItemNs>> = vec![None; all.len()];
    let mut cached_ns = |idx: usize, raw: &str| {
        if let Some(ns) = inline_ns[idx] {
            return ns;
        }
        let ns = classify_inline(raw);
        inline_ns[idx] = Some(ns);
        ns
    };
    let is_self_pref =
        |raw: &str| is_self_prefixed_in_frame(name, raw, opts.frame_idx, opts.enclosing_mod);
    let is_provably_type =
        |idx: usize, raw: &str, cached: &mut dyn FnMut(usize, &str) -> InlineItemNs| {
            is_pure_relative_mod_alias(raw)
                || (opts.ns != RustNs::Macro
                    && (is_local_type_only(frame, raw, opts.frame_idx, opts.enclosing_mod)
                        || cached(idx, raw) == InlineItemNs::TypeOnly))
        };
    let is_value_only =
        |idx: usize, raw: &str, cached: &mut dyn FnMut(usize, &str) -> InlineItemNs| {
            is_local_value_only(
                frame,
                raw,
                opts.frame_idx,
                opts.enclosing_mod,
                opts.allow_const,
            ) || cached(idx, raw) == InlineItemNs::ValueOnly
        };
    match opts.ns {
        RustNs::Type => select_type_bindings(
            all,
            opts,
            is_self_pref,
            |idx, raw, c| is_value_only(idx, raw, c),
            |idx, raw, c| is_provably_type(idx, raw, c),
            &mut cached_ns,
        ),
        RustNs::Value | RustNs::Macro => select_value_or_macro_bindings(
            all,
            opts,
            is_self_pref,
            |idx, raw, c| is_provably_type(idx, raw, c),
            &mut cached_ns,
        ),
    }
}

fn select_value_or_macro_bindings<'f>(
    all: Vec<&'f str>,
    opts: RustUseSelectOpts,
    is_self_pref: impl Fn(&str) -> bool,
    is_provably_type: impl Fn(usize, &str, &mut dyn FnMut(usize, &str) -> InlineItemNs) -> bool,
    cached_ns: &mut dyn FnMut(usize, &str) -> InlineItemNs,
) -> Vec<&'f str> {
    let (mut non_self_count, mut has_self_prefixed) = (0usize, false);
    let mut non_self_is_type_and_value = false;
    for (idx, &raw) in all.iter().enumerate() {
        if is_self_pref(raw) {
            has_self_prefixed = true;
        } else {
            non_self_count += 1;
            if cached_ns(idx, raw) == InlineItemNs::TypeAndValue {
                non_self_is_type_and_value = true;
            }
        }
    }
    // Keep external `Unknown` deduplication when a single non-self alias is reused as a module
    // prefix (`use ext::sub as x; use x::f as x;`), but never drop a `Value`/`Macro` candidate
    // that is provably present in both Type and Value namespaces (`mod foo` + `fn foo`).
    let drop_unique_non_self = has_self_prefixed
        && !opts.has_external_type_source
        && non_self_count == 1
        && !non_self_is_type_and_value;
    let drop_self_for_provable_value = opts.ns == RustNs::Value && non_self_is_type_and_value;
    all.into_iter()
        .enumerate()
        .filter(|&(idx, raw)| {
            let self_pref = is_self_pref(raw);
            if drop_unique_non_self && !self_pref {
                return false;
            }
            if drop_self_for_provable_value && self_pref {
                return false;
            }
            !is_provably_type(idx, raw, cached_ns)
        })
        .map(|(_, raw)| raw)
        .collect()
}

fn select_type_bindings<'f>(
    all: Vec<&'f str>,
    opts: RustUseSelectOpts,
    is_self_pref: impl Fn(&str) -> bool,
    is_value_only: impl Fn(usize, &str, &mut dyn FnMut(usize, &str) -> InlineItemNs) -> bool,
    is_provably_type: impl Fn(usize, &str, &mut dyn FnMut(usize, &str) -> InlineItemNs) -> bool,
    cached_ns: &mut dyn FnMut(usize, &str) -> InlineItemNs,
) -> Vec<&'f str> {
    let mut non_self: Vec<(usize, &'f str)> = Vec::with_capacity(all.len());
    let mut self_pref: Vec<(usize, &'f str)> = Vec::new();
    for (idx, raw) in all.into_iter().enumerate() {
        if is_value_only(idx, raw, cached_ns) {
            continue;
        }
        if is_self_pref(raw) {
            if !opts.skip_self_prefixed {
                self_pref.push((idx, raw));
            }
        } else {
            non_self.push((idx, raw));
        }
    }
    let mut cands = if non_self.is_empty() {
        self_pref
    } else if opts.has_external_type_source {
        non_self.extend(self_pref);
        non_self
    } else {
        non_self
    };
    if cands.len() > 1 {
        let flags: Vec<bool> = cands
            .iter()
            .map(|&(idx, raw)| is_provably_type(idx, raw, cached_ns))
            .collect();
        if flags.iter().any(|&f| f) {
            let mut flags_iter = flags.into_iter();
            cands.retain(|_| flags_iter.next().unwrap_or(false));
        }
    }
    cands.into_iter().map(|(_, raw)| raw).collect()
}

pub(super) fn has_provable_target_for_ns(
    frame: &RustScopeFrame<'_>,
    name: &str,
    selected: &[&str],
    frame_idx: usize,
    enclosing_mod: usize,
    query: FrameQuery,
    mut classify_inline: impl FnMut(&str) -> InlineItemNs,
) -> bool {
    selected.iter().any(|&raw| {
        let inline_ns = classify_inline(raw);
        match query.ns {
            RustNs::Type => {
                raw.strip_prefix("::") == Some(name)
                    || is_pure_relative_mod_alias(raw)
                    || is_local_type_only(frame, raw, frame_idx, enclosing_mod)
                    || matches!(
                        inline_ns,
                        InlineItemNs::TypeOnly | InlineItemNs::TypeAndValue
                    )
            }
            RustNs::Value => {
                is_local_value_only(frame, raw, frame_idx, enclosing_mod, query.allow_const)
                    || matches!(
                        inline_ns,
                        InlineItemNs::ValueOnly | InlineItemNs::TypeAndValue
                    )
            }
            RustNs::Macro => false,
        }
    })
}

pub(super) fn mark_visited(visited: &mut [u64; 4], idx: usize) -> bool {
    if idx >= MAX_TRACKED_FRAMES {
        return false;
    }
    let word = idx / 64;
    let bit = 1u64 << (idx % 64);
    if visited[word] & bit != 0 {
        return false;
    }
    visited[word] |= bit;
    true
}

pub(super) fn rust_scope_depth_error(target_label: &str) -> ClaimLockError {
    ClaimLockError::broken_target(
        target_label,
        "Rust module scope resolution exceeds maximum nesting depth",
    )
}

pub(super) fn rust_path_budget_error(target_label: &str) -> ClaimLockError {
    ClaimLockError::broken_target(
        target_label,
        "Rust resolved import path exceeds extraction budget",
    )
}

impl RustModScopes<'_> {
    /// Classifies an explicit relative/local `use` target when its enclosing inline `mod` chain
    /// is completely visible in the same file (excluding glob/re-export/duplicate-mod ambiguity).
    pub(super) fn classify_inline_use_target(
        &self,
        frame_idx: usize,
        raw: &str,
        allow_const: bool,
    ) -> InlineItemNs {
        let key = (raw.to_owned(), allow_const);
        if let Some(&hit) = self.frames[frame_idx].inline_ns_cache.borrow().get(&key) {
            return hit;
        }
        let result = self.classify_inline_use_target_uncached(frame_idx, raw, allow_const);
        if !self.has_limit_error() {
            let mut cache = self.frames[frame_idx].inline_ns_cache.borrow_mut();
            if cache.len() < MAX_FRAME_CACHE_ENTRIES {
                cache.insert(key, result);
            }
        }
        result
    }

    pub(super) fn has_local_unit_struct_or_const(&self, name: &str) -> bool {
        let norm = strip_rust_raw_ident(name);
        let Some(start_idx) = self.frames.len().checked_sub(1) else {
            return false;
        };
        if !self.frames[start_idx].reachable_has_items(RustNs::Value, false) {
            return false;
        }
        let mut found = false;
        self.walk_reachable_frames(start_idx, |frame| {
            if frame.data.items().is_unit_struct_or_const(norm) {
                found = true;
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        });
        found
    }

    fn lookup_unique_inline_mod_body<'t>(
        &self,
        parsed: &'t ParsedSource,
        parent_body: tree_sitter::Node<'t>,
        mod_name: &str,
    ) -> Option<tree_sitter::Node<'t>> {
        if !self.charge_step() {
            return None;
        }
        let scan = cached_rust_container_scan(parsed, parent_body);
        self.charge_container_once(
            parent_body.id(),
            false,
            scan.child_count,
            scan.inline_mod_bytes,
        );
        let loc = (*scan.inline_mods.get(mod_name)?)?;
        loc.resolve(parent_body)
    }

    fn classify_inline_use_target_uncached(
        &self,
        frame_idx: usize,
        raw: &str,
        allow_const: bool,
    ) -> InlineItemNs {
        let Some(parsed) = self.parsed else {
            return InlineItemNs::Unknown;
        };
        let Some((start_frame_idx, rest)) = self.resolve_inline_start_frame(frame_idx, raw) else {
            return InlineItemNs::Unknown;
        };
        let segs: Vec<&str> = rest.split("::").collect();
        if segs.len() < 2 || segs.len() - 1 > MAX_RUST_MOD_NESTING_DEPTH {
            return InlineItemNs::Unknown;
        }
        let Some(base_path) = self.frames[start_frame_idx].mod_path.as_deref() else {
            return InlineItemNs::Unknown;
        };
        let start_frame = &self.frames[start_frame_idx];
        let first_mod = strip_rust_raw_ident(segs[0]);
        if start_frame.data.map().contains_key(first_mod)
            || start_frame
                .data
                .externs()
                .is_some_and(|e| e.contains_key(first_mod))
        {
            return InlineItemNs::Unknown;
        }
        let mut cur_body = parsed.root_node();
        for seg in base_path {
            let Some(next_body) = self.lookup_unique_inline_mod_body(parsed, cur_body, seg) else {
                return InlineItemNs::Unknown;
            };
            cur_body = next_body;
        }
        for (idx, &seg) in segs[..segs.len() - 1].iter().enumerate() {
            let mod_name = strip_rust_raw_ident(seg);
            if idx > 0 {
                let c = cached_rust_scope_container(parsed, cur_body);
                self.charge_container_once(
                    cur_body.id(),
                    true,
                    scope_container_entry_count(&c).max(1),
                    c.byte_size,
                );
                if c.exhausted || c.map.contains_key(mod_name) || c.externs.contains_key(mod_name) {
                    return InlineItemNs::Unknown;
                }
            }
            let Some(next_body) = self.lookup_unique_inline_mod_body(parsed, cur_body, mod_name)
            else {
                return InlineItemNs::Unknown;
            };
            cur_body = next_body;
        }
        let leaf = cached_rust_scope_container(parsed, cur_body);
        self.charge_container_once(
            cur_body.id(),
            true,
            scope_container_entry_count(&leaf).max(1),
            leaf.byte_size,
        );
        let item = strip_rust_raw_ident(segs[segs.len() - 1]);
        if leaf.exhausted
            || !leaf.globs.is_empty()
            || leaf.map.contains_key(item)
            || leaf.externs.contains_key(item)
        {
            return InlineItemNs::Unknown;
        }
        let in_val = leaf.own_items.values.contains(item);
        let in_ty = leaf.own_items.contains_ex(item, RustNs::Type, allow_const);
        match (in_val, in_ty) {
            (true, false) => InlineItemNs::ValueOnly,
            (false, true) => InlineItemNs::TypeOnly,
            (true, true) => InlineItemNs::TypeAndValue,
            (false, false) => InlineItemNs::Unknown,
        }
    }

    fn resolve_inline_start_frame<'r>(
        &self,
        frame_idx: usize,
        raw: &'r str,
    ) -> Option<(usize, &'r str)> {
        if raw.is_empty() || raw.starts_with("::") || raw.ends_with("::*") {
            return None;
        }
        if let Some(rest) = raw.strip_prefix("crate::") {
            return Some((0, rest));
        }
        if let Some(rest) = raw.strip_prefix("self::") {
            return Some((self.enclosing_mod_frame(frame_idx), rest));
        }
        if raw.starts_with("super::") {
            let mut rest = raw;
            let mut ups = 0usize;
            while let Some(after) = rest.strip_prefix("super::") {
                ups += 1;
                rest = after;
            }
            return Some((self.ancestor_mod_frame(frame_idx, ups)?, rest));
        }
        if frame_idx == 0 && raw.contains("::") {
            let (head, _) = raw.split_once("::")?;
            let f0 = &self.frames[0];
            if !f0.data.map().contains_key(head)
                && !f0.data.externs().is_some_and(|e| e.contains_key(head))
                && !self.root_externs.contains_key(head)
            {
                return Some((0, raw));
            }
        }
        None
    }
}

impl<'a> RustModScopes<'a> {
    pub(super) fn resolve_targets_with_tail(
        &self,
        targets: &ResolvedTargetsRef<'a>,
        tail: &[&str],
        ns: RustNs,
        allow_const: bool,
        next_depth: usize,
    ) -> Option<ResolvedTargetsRef<'a>> {
        let mut out = Vec::with_capacity(targets.as_slice().len());
        for target in targets.as_slice() {
            if self.has_limit_error() {
                return None;
            }
            match target {
                ResolvedTarget::Frame {
                    frame_idx,
                    is_crate_root,
                    tail: existing_tail,
                } => {
                    if !self.resolve_frame_target_with_tail(
                        (*frame_idx, *is_crate_root, existing_tail),
                        tail,
                        (ns, allow_const, next_depth),
                        &mut out,
                    ) {
                        return None;
                    }
                }
                ResolvedTarget::Path(canon) => {
                    let joined = self.join_resolved_tail_checked(canon, tail)?;
                    if !push_unique_target(
                        &mut out,
                        ResolvedTarget::Path(Cow::Owned(joined)),
                        &self.path_limit_exceeded,
                    ) {
                        return None;
                    }
                }
                ResolvedTarget::Local {
                    frame_idx,
                    tail: existing_tail,
                } => {
                    let joined = self.join_resolved_tail_checked(existing_tail, tail)?;
                    if !push_unique_target(
                        &mut out,
                        ResolvedTarget::Local {
                            frame_idx: *frame_idx,
                            tail: Cow::Owned(joined),
                        },
                        &self.path_limit_exceeded,
                    ) {
                        return None;
                    }
                }
            }
        }
        ResolvedTargets::from_vec(out)
    }

    fn resolve_frame_target_with_tail(
        &self,
        (frame_idx, is_crate_root, existing_tail): (usize, bool, &str),
        tail: &[&str],
        (ns, allow_const, next_depth): (RustNs, bool, usize),
        out: &mut Vec<ResolvedTargetRef<'a>>,
    ) -> bool {
        if existing_tail.is_empty() {
            if let Some(deeper) =
                self.resolve_head_targets_in_frame(frame_idx, tail, ns, allow_const, next_depth)
            {
                return deeper.as_slice().iter().all(|resolved| {
                    push_unique_target(out, resolved.clone(), &self.path_limit_exceeded)
                });
            }
            if self.has_limit_error() {
                return false;
            }
            let Some(new_tail) = self.join_segments_checked(tail) else {
                return false;
            };
            return push_unique_target(
                out,
                ResolvedTarget::Frame {
                    frame_idx,
                    is_crate_root,
                    tail: Cow::Owned(new_tail),
                },
                &self.path_limit_exceeded,
            );
        }
        let Some(joined) = self.join_resolved_tail_checked(existing_tail, tail) else {
            return false;
        };
        push_unique_target(
            out,
            ResolvedTarget::Frame {
                frame_idx,
                is_crate_root,
                tail: Cow::Owned(joined),
            },
            &self.path_limit_exceeded,
        )
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/treesitter/rust_use_select.rs"]
mod tests;
