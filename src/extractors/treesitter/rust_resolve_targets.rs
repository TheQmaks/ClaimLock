use std::borrow::Cow;
use std::cell::Cell;

use super::rust_items::RustNs;
use super::rust_scopes::RustScopeFrame;

pub(super) const MAX_RUST_RESOLVED_PATH_BYTES: usize = 64 * 1024;
pub(super) const MAX_RUST_MULTI_TARGETS: usize = 16;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ResolvedTarget<S = String> {
    Path(S),
    Frame {
        frame_idx: usize,
        is_crate_root: bool,
        tail: S,
    },
    Local {
        frame_idx: Option<usize>,
        tail: S,
    },
}

impl<S: AsRef<str>> ResolvedTarget<S> {
    pub(super) fn as_pure_frame(&self) -> Option<usize> {
        match self {
            Self::Frame {
                frame_idx, tail, ..
            } if tail.as_ref().is_empty() => Some(*frame_idx),
            _ => None,
        }
    }

    pub(super) const fn is_local(&self) -> bool {
        matches!(self, Self::Local { .. })
    }
}

impl ResolvedTarget<Cow<'_, str>> {
    pub(super) fn to_owned_target(&self) -> ResolvedTarget<String> {
        match self {
            Self::Path(p) => ResolvedTarget::Path(p.as_ref().to_owned()),
            Self::Frame {
                frame_idx,
                is_crate_root,
                tail,
            } => ResolvedTarget::Frame {
                frame_idx: *frame_idx,
                is_crate_root: *is_crate_root,
                tail: tail.as_ref().to_owned(),
            },
            Self::Local { frame_idx, tail } => ResolvedTarget::Local {
                frame_idx: *frame_idx,
                tail: tail.as_ref().to_owned(),
            },
        }
    }

    pub(super) fn from_owned(target: ResolvedTarget<String>) -> Self {
        match target {
            ResolvedTarget::Path(p) => Self::Path(Cow::Owned(p)),
            ResolvedTarget::Frame {
                frame_idx,
                is_crate_root,
                tail,
            } => Self::Frame {
                frame_idx,
                is_crate_root,
                tail: Cow::Owned(tail),
            },
            ResolvedTarget::Local { frame_idx, tail } => Self::Local {
                frame_idx,
                tail: Cow::Owned(tail),
            },
        }
    }
}

pub(super) type ResolvedTargetRef<'a> = ResolvedTarget<Cow<'a, str>>;

#[derive(Debug, Clone)]
pub(super) enum ResolvedTargets<S = String> {
    One(ResolvedTarget<S>),
    Many(Vec<ResolvedTarget<S>>),
}

impl<S> ResolvedTargets<S> {
    pub(super) fn from_vec(vec: Vec<ResolvedTarget<S>>) -> Option<Self> {
        match vec.len() {
            0 => None,
            1 => vec.into_iter().next().map(Self::One),
            _ => Some(Self::Many(vec)),
        }
    }

    pub(super) fn as_slice(&self) -> &[ResolvedTarget<S>] {
        match self {
            Self::One(t) => std::slice::from_ref(t),
            Self::Many(v) => v.as_slice(),
        }
    }
}

impl ResolvedTargets<Cow<'_, str>> {
    pub(super) fn to_owned_targets(&self) -> ResolvedTargets<String> {
        match self {
            Self::One(t) => ResolvedTargets::One(t.to_owned_target()),
            Self::Many(v) => {
                ResolvedTargets::Many(v.iter().map(ResolvedTarget::to_owned_target).collect())
            }
        }
    }

    pub(super) fn from_owned(targets: ResolvedTargets<String>) -> Self {
        match targets {
            ResolvedTargets::One(t) => Self::One(ResolvedTarget::from_owned(t)),
            ResolvedTargets::Many(v) => {
                Self::Many(v.into_iter().map(ResolvedTarget::from_owned).collect())
            }
        }
    }
}

pub(super) type ResolvedTargetsRef<'a> = ResolvedTargets<Cow<'a, str>>;

#[derive(Debug, Clone)]
pub(super) enum TargetDepths {
    Uniform(usize),
    PerTarget(Vec<usize>),
}

impl TargetDepths {
    pub(super) fn from_vec(depths: Vec<usize>) -> Self {
        let Some(&first) = depths.first() else {
            return Self::Uniform(0);
        };
        if depths.iter().all(|&d| d == first) {
            Self::Uniform(first)
        } else {
            Self::PerTarget(depths)
        }
    }

    pub(super) fn depth_at(&self, idx: usize) -> usize {
        match self {
            Self::Uniform(d) => *d,
            Self::PerTarget(ds) => ds[idx],
        }
    }
}

pub(super) enum FrameResolve<'a> {
    Found(ResolvedTargetsRef<'a>, TargetDepths),
    LocalItem(Option<usize>, usize),
    NotFound,
}

#[derive(Clone, Copy)]
pub(super) struct FrameQuery {
    pub(super) ns: RustNs,
    pub(super) allow_const: bool,
    pub(super) skip_self_prefixed: bool,
}

impl FrameQuery {
    pub(super) const fn new(ns: RustNs, allow_const: bool, skip_self_prefixed: bool) -> Self {
        Self {
            ns,
            allow_const,
            skip_self_prefixed,
        }
    }

    pub(super) const fn inherited(self) -> Self {
        Self {
            skip_self_prefixed: false,
            ..self
        }
    }
}

pub(super) fn push_unique_target<'a>(
    out: &mut Vec<ResolvedTargetRef<'a>>,
    target: ResolvedTargetRef<'a>,
    path_limit_exceeded: &Cell<bool>,
) -> bool {
    if out.contains(&target) {
        return true;
    }
    if out.len() >= MAX_RUST_MULTI_TARGETS {
        path_limit_exceeded.set(true);
        return false;
    }
    out.push(target);
    true
}

pub(super) fn push_unique_depth_target<'a>(
    out: &mut Vec<(ResolvedTargetRef<'a>, usize)>,
    target: ResolvedTargetRef<'a>,
    depth: usize,
    path_limit_exceeded: &Cell<bool>,
) -> bool {
    if let Some(existing) = out.iter_mut().find(|(t, _)| *t == target) {
        existing.1 = existing.1.max(depth);
        return true;
    }
    if out.len() >= MAX_RUST_MULTI_TARGETS {
        path_limit_exceeded.set(true);
        return false;
    }
    out.push((target, depth));
    true
}

pub(super) fn frame_relative_prefix(
    frames: &[RustScopeFrame<'_>],
    caller_mod: usize,
    target_frame_idx: usize,
    is_crate_root: bool,
) -> Cow<'static, str> {
    if is_crate_root {
        return Cow::Borrowed("crate");
    }
    if target_frame_idx == caller_mod {
        return Cow::Borrowed("self");
    }
    let mut hops = 0usize;
    let mut cur = caller_mod;
    while cur > target_frame_idx {
        cur -= 1;
        if frames[cur].is_mod {
            hops += 1;
        }
    }
    if cur != target_frame_idx || hops == 0 {
        return Cow::Borrowed("crate");
    }
    if hops == 1 {
        Cow::Borrowed("super")
    } else {
        let mut out = String::with_capacity(hops * 7 - 2);
        for i in 0..hops {
            if i > 0 {
                out.push_str("::");
            }
            out.push_str("super");
        }
        Cow::Owned(out)
    }
}

fn render_frame_tail<'a>(
    frames: &[RustScopeFrame<'_>],
    caller_mod: usize,
    frame_idx: usize,
    is_crate_root: bool,
    tail: &str,
    path_limit_exceeded: &Cell<bool>,
) -> Option<Cow<'a, str>> {
    let prefix = frame_relative_prefix(frames, caller_mod, frame_idx, is_crate_root);
    let total = prefix.len().saturating_add(2).saturating_add(tail.len());
    if total > MAX_RUST_RESOLVED_PATH_BYTES {
        path_limit_exceeded.set(true);
        return None;
    }
    Some(Cow::Owned(format!("{prefix}::{tail}")))
}

pub(super) fn push_rendered_target<'a>(
    frames: &[RustScopeFrame<'_>],
    caller_mod: usize,
    target: ResolvedTargetRef<'a>,
    include_local: bool,
    path_limit_exceeded: &Cell<bool>,
    out: &mut Vec<Cow<'a, str>>,
) -> bool {
    if !include_local && target.is_local() {
        return true;
    }
    let Some(path) = render_target_for_caller(frames, caller_mod, target, path_limit_exceeded)
    else {
        return !path_limit_exceeded.get();
    };
    if !out.iter().any(|existing| existing == &path) {
        out.push(path);
    }
    true
}

pub(super) fn render_target_for_caller<'a>(
    frames: &[RustScopeFrame<'_>],
    caller_mod: usize,
    target: ResolvedTargetRef<'a>,
    path_limit_exceeded: &Cell<bool>,
) -> Option<Cow<'a, str>> {
    match target {
        ResolvedTarget::Path(p) => Some(p),
        ResolvedTarget::Frame {
            frame_idx,
            is_crate_root,
            tail,
        } => {
            if tail.is_empty() {
                Some(frame_relative_prefix(
                    frames,
                    caller_mod,
                    frame_idx,
                    is_crate_root,
                ))
            } else {
                render_frame_tail(
                    frames,
                    caller_mod,
                    frame_idx,
                    is_crate_root,
                    &tail,
                    path_limit_exceeded,
                )
            }
        }
        ResolvedTarget::Local { frame_idx, tail } => match frame_idx {
            Some(idx) if idx != caller_mod => {
                render_frame_tail(frames, caller_mod, idx, false, &tail, path_limit_exceeded)
            }
            _ => Some(tail),
        },
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/treesitter/rust_resolve_targets.rs"]
mod tests;
