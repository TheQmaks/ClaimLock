use std::collections::VecDeque;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use crate::errors::ClaimLockError;

#[cfg(any(target_os = "macos", windows))]
use super::load_dir_entry_names;
#[cfg(any(target_os = "macos", windows))]
use super::paths::normalize_platform_path;
use super::paths::{
    PathValidationMode, invalid_err, is_git_segment, is_git_segment_bytes,
    is_safe_path_segment_for_mode, path_to_posix, strip_repo_prefix_without_deref,
};
use super::{CachedPrefixState, MAX_SYMLINK_HOPS, VerifiedDirCache};

pub(super) const MAX_CONTAINMENT_STEPS: usize = 8_192;

#[derive(Clone, Copy)]
pub(super) struct ContainmentContext<'a> {
    pub(super) canonical_root: &'a Path,
    pub(super) raw_path: &'a str,
    pub(super) dir_cache: Option<&'a VerifiedDirCache>,
    pub(super) mode: PathValidationMode,
    pub(super) allow_repo_root: bool,
}

#[derive(Debug, Clone)]
pub(super) struct WalkState {
    pub(super) cur: PathBuf,
    pub(super) cur_depth: usize,
    pub(super) hops: usize,
    pub(super) steps: usize,
    pub(super) missing_depth: usize,
    pub(super) cur_is_non_dir: bool,
    pub(super) broken_traversal: bool,
    pub(super) case_mismatch: bool,
    pub(super) canonical_rel: Option<String>,
    pub(super) symlink_hops: Vec<String>,
    pub(super) last_meta: Option<fs::Metadata>,
}

impl WalkState {
    const fn at_root(root: PathBuf) -> Self {
        Self {
            cur: root,
            cur_depth: 0,
            hops: 0,
            steps: 0,
            missing_depth: 0,
            cur_is_non_dir: false,
            broken_traversal: false,
            case_mismatch: false,
            canonical_rel: None,
            symlink_hops: Vec::new(),
            last_meta: None,
        }
    }

    fn from_cached(prefix: CachedPrefixState) -> Self {
        Self {
            cur: prefix.cur,
            cur_depth: prefix.cur_depth,
            hops: prefix.hops,
            steps: prefix.steps,
            missing_depth: prefix.missing_depth,
            cur_is_non_dir: prefix.cur_is_non_dir,
            broken_traversal: prefix.broken_traversal,
            case_mismatch: prefix.case_mismatch,
            canonical_rel: None,
            symlink_hops: prefix.symlink_hops,
            last_meta: None,
        }
    }

    fn to_cached(&self) -> CachedPrefixState {
        CachedPrefixState {
            cur: self.cur.clone(),
            cur_depth: self.cur_depth,
            hops: self.hops,
            steps: self.steps,
            missing_depth: self.missing_depth,
            cur_is_non_dir: self.cur_is_non_dir,
            broken_traversal: self.broken_traversal,
            case_mismatch: self.case_mismatch,
            symlink_hops: self.symlink_hops.clone(),
        }
    }
}

#[cfg(test)]
pub(super) fn find_cached_dir_prefix(
    canonical_root: &Path,
    parts: &[&str],
    dir_cache: Option<&VerifiedDirCache>,
    mode: PathValidationMode,
) -> (PathBuf, usize) {
    if let Some(cache) = dir_cache
        && parts.len() > 1
    {
        let max_depth = cache.max_depth();
        if max_depth == 0 {
            return (canonical_root.to_path_buf(), 0);
        }
        let limit = (parts.len() - 1).min(max_depth);
        let mut candidate = canonical_root.to_path_buf();
        for seg in &parts[..limit] {
            if is_git_segment(seg) || !is_safe_path_segment_for_mode(OsStr::new(seg), mode) {
                return (canonical_root.to_path_buf(), 0);
            }
            candidate.push(seg);
            if !candidate.starts_with(canonical_root) {
                return (canonical_root.to_path_buf(), 0);
            }
        }
        for idx in (1..=limit).rev() {
            if cache.contains(&candidate) {
                return (candidate, idx);
            }
            candidate.pop();
        }
    }
    (canonical_root.to_path_buf(), 0)
}

fn find_cached_prefix_state(
    canonical_root: &Path,
    parts: &[&str],
    raw_path: &str,
    dir_cache: Option<&VerifiedDirCache>,
    mode: PathValidationMode,
) -> Result<(WalkState, usize), (ClaimLockError, Vec<String>)> {
    let Some(cache) = dir_cache else {
        return Ok((WalkState::at_root(canonical_root.to_path_buf()), 0));
    };
    if parts.len() <= 1 {
        return Ok((WalkState::at_root(canonical_root.to_path_buf()), 0));
    }
    let max_d = cache.max_depth().max(cache.max_prefix_depth());
    if max_d == 0 {
        return Ok((WalkState::at_root(canonical_root.to_path_buf()), 0));
    }
    let limit = (parts.len() - 1).min(max_d);
    for seg in &parts[..limit] {
        if is_git_segment(seg) || !is_safe_path_segment_for_mode(OsStr::new(seg), mode) {
            return Ok((WalkState::at_root(canonical_root.to_path_buf()), 0));
        }
    }
    // Binary search over prefix lengths keeps cache probing O(log L) probes and O(L) hashed bytes.
    let mut candidate = canonical_root.to_path_buf();
    let mut cur_len = 0usize;
    let mut lo = 1usize;
    let mut hi = limit;
    let mut best: Option<(WalkState, usize)> = None;
    while lo <= hi {
        let mid = lo + (hi - lo) / 2;
        if mid > cur_len {
            for seg in &parts[cur_len..mid] {
                candidate.push(seg);
            }
        } else {
            for _ in mid..cur_len {
                candidate.pop();
            }
        }
        cur_len = mid;
        if !candidate.starts_with(canonical_root) {
            return Ok((WalkState::at_root(canonical_root.to_path_buf()), 0));
        }
        if cache.contains(&candidate) {
            let mut st = WalkState::at_root(candidate.clone());
            st.cur_depth = mid;
            st.steps = mid;
            best = Some((st, mid));
            lo = mid + 1;
        } else if let Some(entry) = cache.get_dir_prefix(canonical_root, &candidate) {
            match entry {
                Ok(cached) => {
                    best = Some((WalkState::from_cached(cached), mid));
                    lo = mid + 1;
                }
                Err((detail, hops)) => {
                    return Err((ClaimLockError::invalid_target(raw_path, detail), hops));
                }
            }
        } else {
            hi = mid - 1;
        }
    }
    Ok(best.unwrap_or_else(|| (WalkState::at_root(canonical_root.to_path_buf()), 0)))
}

fn build_logical_prefix(canonical_root: &Path, prefix_parts: &[&str]) -> PathBuf {
    let mut logical = canonical_root.to_path_buf();
    logical.extend(prefix_parts);
    logical
}

/// Resolves every component and symlink hop from `canonical_root`, failing closed on
/// external targets, symlink loops, or unreadable intermediate directories while allowing
/// broken symlinks whose resolved destination remains inside `canonical_root`.
pub(super) fn verify_containment_hop_by_hop(
    canonical_root: &Path,
    parts: &[&str],
    raw_path: &str,
    dir_cache: Option<&VerifiedDirCache>,
    mode: PathValidationMode,
) -> Result<WalkState, ClaimLockError> {
    verify_containment_hop_by_hop_with_hops(canonical_root, parts, raw_path, dir_cache, mode)
        .map_err(|(err, _)| err)
}

fn advance_missing_tail(
    ctx: ContainmentContext<'_>,
    state: &mut WalkState,
    tail: &[&str],
) -> Result<(), ClaimLockError> {
    let remaining = tail.len();
    state.steps = state.steps.saturating_add(remaining);
    if state.steps > MAX_CONTAINMENT_STEPS {
        return Err(ClaimLockError::invalid_target(
            ctx.raw_path,
            format!("target path exceeds maximum of {MAX_CONTAINMENT_STEPS} containment steps"),
        ));
    }
    state.broken_traversal |= state.cur_is_non_dir;
    state.missing_depth = state.missing_depth.saturating_add(remaining);
    state.last_meta = None;
    for tail_seg in tail {
        validate_hop_segment(OsStr::new(tail_seg), ctx.raw_path, ctx.mode)?;
        state.cur.push(tail_seg);
    }
    Ok(())
}

pub(super) fn verify_containment_hop_by_hop_with_hops(
    canonical_root: &Path,
    parts: &[&str],
    raw_path: &str,
    dir_cache: Option<&VerifiedDirCache>,
    mode: PathValidationMode,
) -> Result<WalkState, (ClaimLockError, Vec<String>)> {
    let (mut state, start_idx) =
        find_cached_prefix_state(canonical_root, parts, raw_path, dir_cache, mode)?;
    let ctx = ContainmentContext {
        canonical_root,
        raw_path,
        dir_cache,
        mode,
        allow_repo_root: false,
    };
    let last_idx = parts.len().saturating_sub(1);
    for (idx, seg) in parts.iter().enumerate().skip(start_idx) {
        if state.missing_depth > 0 {
            if let Err(err) = advance_missing_tail(ctx, &mut state, &parts[idx..]) {
                return Err((err, state.symlink_hops));
            }
            break;
        }
        let is_prefix = idx < last_idx;
        let mut pending = VecDeque::from([OsString::from(seg)]);
        if let Err(err) = advance_containment_steps(ctx, &mut state, &mut pending, is_prefix) {
            if is_prefix
                && let Some(cache) = dir_cache
                && let ClaimLockError::TargetResolution { ref detail, .. } = err
            {
                let logical = build_logical_prefix(canonical_root, &parts[..=idx]);
                cache.insert_dir_prefix(
                    canonical_root,
                    logical,
                    idx + 1,
                    Err((detail.clone(), state.symlink_hops.clone())),
                );
            }
            return Err((err, state.symlink_hops));
        }
        let should_cache_prefix = (state.missing_depth == 0
            && (state.hops > 0
                || state.cur_is_non_dir
                || state.broken_traversal
                || state.case_mismatch))
            || (state.missing_depth == 1 && !state.cur_is_non_dir);
        if is_prefix
            && let Some(cache) = dir_cache
            && should_cache_prefix
        {
            let logical = build_logical_prefix(canonical_root, &parts[..=idx]);
            cache.insert_dir_prefix(canonical_root, logical, idx + 1, Ok(state.to_cached()));
        }
    }
    if (!ctx.allow_repo_root && state.cur == ctx.canonical_root)
        || !state.cur.starts_with(ctx.canonical_root)
    {
        return Err((
            ClaimLockError::invalid_target(
                ctx.raw_path,
                "target path escapes repository root via symlink",
            ),
            state.symlink_hops,
        ));
    }
    #[cfg(any(target_os = "macos", windows))]
    if state.missing_depth == 0
        && !state.broken_traversal
        && let Some(actual_rel) = find_disk_case_mismatch_rel(ctx.canonical_root, &state.cur)
    {
        state.case_mismatch = true;
        state.canonical_rel = Some(actual_rel);
    }
    Ok(state)
}

pub(super) fn validate_hop_segment(
    seg: &OsStr,
    raw_path: &str,
    mode: PathValidationMode,
) -> Result<(), ClaimLockError> {
    if is_git_segment_bytes(seg.as_encoded_bytes()) {
        return invalid_err(raw_path, "target path cannot access .git directory");
    }
    if !is_safe_path_segment_for_mode(seg, mode) {
        return invalid_err(raw_path, "target path contains invalid path segment");
    }
    Ok(())
}

fn step_parent_dir(
    state: &mut WalkState,
    canonical_root: &Path,
    raw_path: &str,
) -> Result<(), ClaimLockError> {
    if state.missing_depth > 0 {
        state.missing_depth -= 1;
        state.broken_traversal = true;
    } else if state.cur_is_non_dir {
        state.cur_is_non_dir = false;
        state.broken_traversal = true;
    }
    if state.cur == canonical_root || !state.cur.pop() || !state.cur.starts_with(canonical_root) {
        return invalid_err(raw_path, "target path escapes repository root via symlink");
    }
    state.cur_depth = state.cur_depth.saturating_sub(1);
    state.last_meta = None;
    Ok(())
}

pub(super) fn verify_containment_steps(
    ctx: ContainmentContext<'_>,
    cur: PathBuf,
    cur_depth: usize,
    mut pending: VecDeque<OsString>,
) -> Result<(PathBuf, Option<fs::Metadata>), ClaimLockError> {
    let mut state = WalkState::at_root(cur);
    state.cur_depth = cur_depth;
    advance_containment_steps(ctx, &mut state, &mut pending, false)?;
    if state.broken_traversal {
        return invalid_err(
            ctx.raw_path,
            "path traverses through a missing or non-directory component",
        );
    }
    if (!ctx.allow_repo_root && state.cur == ctx.canonical_root)
        || !state.cur.starts_with(ctx.canonical_root)
    {
        return invalid_err(
            ctx.raw_path,
            "target path escapes repository root via symlink",
        );
    }
    Ok((state.cur, state.last_meta))
}

fn advance_containment_steps(
    ctx: ContainmentContext<'_>,
    state: &mut WalkState,
    pending: &mut VecDeque<OsString>,
    has_trailing_segments: bool,
) -> Result<(), ClaimLockError> {
    while let Some(seg) = pending.pop_front() {
        state.steps += 1;
        if state.steps > MAX_CONTAINMENT_STEPS {
            return invalid_err(
                ctx.raw_path,
                format!("target path exceeds maximum of {MAX_CONTAINMENT_STEPS} containment steps"),
            );
        }
        if seg.is_empty() {
            continue;
        }
        if seg == "." {
            if state.cur_is_non_dir {
                state.broken_traversal = true;
            }
            continue;
        }
        if seg == ".." {
            step_parent_dir(state, ctx.canonical_root, ctx.raw_path)?;
            continue;
        }
        let is_intermediate = has_trailing_segments || !pending.is_empty();
        step_normal_segment(ctx, state, &seg, is_intermediate, pending)?;
    }
    Ok(())
}

fn step_normal_segment(
    ctx: ContainmentContext<'_>,
    state: &mut WalkState,
    seg: &OsStr,
    is_intermediate: bool,
    pending: &mut VecDeque<OsString>,
) -> Result<(), ClaimLockError> {
    validate_hop_segment(seg, ctx.raw_path, ctx.mode)?;
    state.cur.push(seg);
    if !state.cur.starts_with(ctx.canonical_root) {
        return invalid_err(ctx.raw_path, "target path escapes repository root");
    }
    if state.cur_is_non_dir || state.missing_depth > 0 {
        if state.cur_is_non_dir {
            state.broken_traversal = true;
        }
        state.missing_depth += 1;
        state.last_meta = None;
        return Ok(());
    }
    if is_intermediate
        && ctx
            .dir_cache
            .is_some_and(|cache| cache.contains(&state.cur))
    {
        state.cur_depth += 1;
        state.last_meta = None;
        return Ok(());
    }
    match fs::symlink_metadata(&state.cur) {
        Ok(meta) if meta.file_type().is_symlink() => {
            state.last_meta = None;
            let link_target = fs::read_link(&state.cur).map_err(|err| {
                ClaimLockError::invalid_target(
                    ctx.raw_path,
                    format!("failed to inspect symlink target: {err}"),
                )
            })?;
            record_symlink_hop(ctx, state, seg, &meta);
            state.cur.pop();
            expand_symlink_target(
                ctx.canonical_root,
                &link_target,
                ctx.raw_path,
                state,
                pending,
            )
        }
        Ok(meta) => {
            let is_dir = meta.file_type().is_dir();
            state.cur_depth += 1;
            state.cur_is_non_dir = !is_dir;
            if is_intermediate && is_dir {
                cache_verified_dir_if_exact(ctx, state);
            }
            state.last_meta =
                (state.hops == 0 && !state.broken_traversal && !is_intermediate).then_some(meta);
            Ok(())
        }
        Err(err) if err.kind() == ErrorKind::NotFound => {
            state.missing_depth = 1;
            state.last_meta = None;
            Ok(())
        }
        Err(err) => invalid_err(
            ctx.raw_path,
            format!("failed to verify path containment: {err}"),
        ),
    }
}

fn cache_verified_dir_if_exact(ctx: ContainmentContext<'_>, state: &mut WalkState) {
    #[cfg(any(target_os = "macos", windows))]
    if find_disk_case_mismatch_rel(ctx.canonical_root, &state.cur).is_some() {
        state.case_mismatch = true;
        return;
    }
    if let Some(cache) = ctx.dir_cache
        && state.cur.starts_with(ctx.canonical_root)
    {
        cache.insert(state.cur.clone(), state.cur_depth);
    }
}

fn push_hop_unique(hops: &mut Vec<String>, hop: String) {
    if !hop.is_empty() && !hops.contains(&hop) {
        hops.push(hop);
    }
}

fn record_symlink_hop(
    ctx: ContainmentContext<'_>,
    state: &mut WalkState,
    seg: &OsStr,
    meta: &fs::Metadata,
) {
    let default_hop = state
        .cur
        .strip_prefix(ctx.canonical_root)
        .ok()
        .and_then(path_to_posix);
    #[cfg(any(target_os = "macos", windows))]
    if let Some(parent) = state.cur.parent()
        && let Some(seg_str) = seg.to_str()
    {
        #[cfg(target_os = "macos")]
        use std::os::unix::fs::MetadataExt;

        let seg_nfc = normalize_platform_path(seg_str);
        let dir_names = match ctx.dir_cache {
            Some(cache) => cache.get_or_load_dir_entry_names(parent),
            None => load_dir_entry_names(parent).map(std::sync::Arc::new),
        };
        let parent_actual = find_disk_case_mismatch_rel(ctx.canonical_root, parent);
        let parent_posix = parent_actual.as_deref().map(str::to_owned).or_else(|| {
            parent
                .strip_prefix(ctx.canonical_root)
                .ok()
                .and_then(path_to_posix)
        });
        state.case_mismatch |= parent_actual.is_some();
        let mut actual_segs: Vec<String> = Vec::new();
        if let Some(names) = dir_names {
            if !names.exact.contains(seg_nfc.as_ref()) {
                state.case_mismatch = true;
                #[cfg(target_os = "macos")]
                if let Some(cands) = names.by_ino.get(&meta.ino()) {
                    let seg_low = seg_nfc.to_lowercase();
                    let matched: Vec<_> = cands
                        .iter()
                        .filter(|c| c.to_lowercase() == seg_low)
                        .cloned()
                        .collect();
                    actual_segs = if matched.is_empty() {
                        cands.clone()
                    } else {
                        matched
                    };
                }
                #[cfg(windows)]
                if let Some(c) = names.folded.get(&seg_nfc.to_lowercase()) {
                    actual_segs.push(c.clone());
                }
            }
        } else {
            state.case_mismatch = true;
        }
        if actual_segs.is_empty() && parent_actual.is_some() {
            actual_segs.push(seg_nfc.into_owned());
        }
        if !actual_segs.is_empty() {
            for name in actual_segs {
                let hop = match parent_posix.as_deref() {
                    Some(p) if !p.is_empty() => format!("{p}/{name}"),
                    _ => name,
                };
                push_hop_unique(&mut state.symlink_hops, hop);
            }
            return;
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = meta;
    #[cfg(not(any(target_os = "macos", windows)))]
    let _ = seg;
    if let Some(posix) = default_hop {
        push_hop_unique(&mut state.symlink_hops, posix);
    }
}

#[cfg(any(target_os = "macos", windows))]
fn find_disk_case_mismatch_rel(canonical_root: &Path, cur: &Path) -> Option<String> {
    if cur == canonical_root {
        return None;
    }
    let canon = fs::canonicalize(cur).ok()?;
    let actual_rel = canon
        .strip_prefix(canonical_root)
        .ok()
        .and_then(path_to_posix)?;
    let expected_rel = cur
        .strip_prefix(canonical_root)
        .ok()
        .and_then(path_to_posix)?;
    (actual_rel != expected_rel).then_some(actual_rel)
}

fn expand_symlink_target(
    canonical_root: &Path,
    link_target: &Path,
    raw_path: &str,
    state: &mut WalkState,
    pending: &mut VecDeque<OsString>,
) -> Result<(), ClaimLockError> {
    state.hops += 1;
    if state.hops > MAX_SYMLINK_HOPS {
        return invalid_err(
            raw_path,
            "target path exceeds maximum symlink depth (possible symlink loop)",
        );
    }

    let trailing_dir = has_trailing_dir_indicator(link_target);
    if has_root_or_prefix(link_target) {
        // Strip `canonical_root` without folding `..` first so intermediate symlinks
        // (e.g. `<repo>/esc/../etc/passwd` where `esc -> /tmp`) are verified hop-by-hop.
        let Some(stripped) = strip_repo_prefix_without_deref(link_target, canonical_root) else {
            return invalid_err(raw_path, "target path escapes repository root via symlink");
        };
        state.cur = canonical_root.to_path_buf();
        state.cur_depth = 0;
        state.cur_is_non_dir = false;
        if trailing_dir {
            pending.push_front(OsString::from("."));
        }
        prepend_path_components(pending, &stripped);
    } else {
        if trailing_dir {
            pending.push_front(OsString::from("."));
        }
        prepend_path_components(pending, link_target);
    }
    Ok(())
}

fn has_trailing_dir_indicator(path: &Path) -> bool {
    let bytes = path.as_os_str().as_encoded_bytes();
    bytes.ends_with(b"/")
        || bytes.ends_with(b"/.")
        || (cfg!(windows) && (bytes.ends_with(b"\\") || bytes.ends_with(b"\\.")))
}

pub(super) fn has_root_or_prefix(path: &Path) -> bool {
    path.is_absolute()
        || path
            .components()
            .any(|c| matches!(c, Component::RootDir | Component::Prefix(_)))
        || path
            .to_str()
            .is_some_and(|s| s.starts_with(r"\\?\") || s.starts_with(r"\??\"))
}

pub(super) fn prepend_path_components(pending: &mut VecDeque<OsString>, path: &Path) {
    let mut comps: Vec<OsString> = Vec::new();
    for comp in path.components() {
        match comp {
            Component::Normal(os) => comps.push(os.to_os_string()),
            Component::ParentDir => comps.push(OsString::from("..")),
            Component::CurDir | Component::RootDir | Component::Prefix(_) => {}
        }
    }
    for comp in comps.into_iter().rev() {
        pending.push_front(comp);
    }
}

#[cfg(test)]
#[path = "../../tests/unit/config/containment.rs"]
mod tests;
