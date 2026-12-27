use std::borrow::Cow;
use std::collections::VecDeque;
use std::ffi::OsStr;
use std::fs;
use std::path::{Component, Path, PathBuf};

use crate::errors::ClaimLockError;

use super::VerifiedDirCache;
#[cfg(test)]
use super::containment::find_cached_dir_prefix;
use super::containment::{
    ContainmentContext, WalkState, has_root_or_prefix, prepend_path_components,
    validate_hop_segment, verify_containment_hop_by_hop, verify_containment_hop_by_hop_with_hops,
    verify_containment_steps,
};

const MAX_TARGET_PATH_BYTES: usize = 4_096;
const MAX_TARGET_PATH_SEGMENTS: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PathValidationMode {
    DirectiveTarget,
    WalkedSource,
}

/// Extraction-phase target path resolved through all in-repo symlinks so opening it with
/// `O_NOFOLLOW` prevents leaf-symlink TOCTOU escapes and avoids OS `MAXSYMLINKS` limits.
#[derive(Debug, Clone)]
pub(crate) struct ResolvedExtractionTarget {
    pub(crate) rel_posix: String,
    pub(crate) resolved_path: PathBuf,
    pub(crate) broken_traversal: bool,
    pub(crate) case_mismatch: bool,
}

/// Scan-phase physical path and intermediate symlink hops recorded for a directive target
/// so `--changed-only` / `--base` and `refs` match retargeted symlinks and chains.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ResolvedTargetPaths {
    pub(crate) physical: Option<String>,
    pub(crate) symlink_hops: Vec<String>,
}

pub(super) fn normalize_platform_path(raw: &str) -> Cow<'_, str> {
    #[cfg(target_os = "macos")]
    {
        if raw.is_ascii() {
            Cow::Borrowed(raw)
        } else {
            use unicode_normalization::UnicodeNormalization;
            Cow::Owned(raw.nfc().collect())
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        Cow::Borrowed(raw)
    }
}

pub(crate) fn canonicalize_repo_root(repo_root: &Path) -> Result<PathBuf, ClaimLockError> {
    fs::canonicalize(repo_root).map_err(|err| {
        ClaimLockError::Config(format!(
            "failed to resolve repository root {}: {err}",
            repo_root.display()
        ))
    })
}

/// Validates a CLI-supplied repo-relative path using platform CLI semantics (preserving `\` on
/// Unix) and verifies containment inside `repo_root`.
pub(crate) fn resolve_safe_cli_repo_path(
    repo_root: &Path,
    raw_path: &str,
) -> Result<(String, PathBuf), ClaimLockError> {
    let canonical_root = canonicalize_repo_root(repo_root)?;
    #[cfg(windows)]
    let mode = PathValidationMode::DirectiveTarget;
    #[cfg(not(windows))]
    let mode = PathValidationMode::WalkedSource;
    let parts = normalize_and_validate_segments(raw_path, mode)?;
    let part_refs: Vec<&str> = parts.iter().map(String::as_str).collect();
    let _ = verify_containment_hop_by_hop(&canonical_root, &part_refs, raw_path, None, mode)?;
    let mut joined = canonical_root;
    for part in &parts {
        joined.push(part);
    }
    Ok((parts.join("/"), joined))
}

/// Validates that `raw_path` is a repo-relative path that cannot escape `repo_root`,
/// even via multi-hop or broken symlinks, and returns `(posix_rel_path, joined_path)`.
#[cfg(test)]
pub(crate) fn resolve_safe_repo_path(
    repo_root: &Path,
    raw_path: &str,
) -> Result<(String, PathBuf), ClaimLockError> {
    let canonical_root = canonicalize_repo_root(repo_root)?;
    resolve_safe_repo_path_with_root(&canonical_root, raw_path)
}

#[cfg(test)]
pub(crate) fn resolve_safe_repo_path_with_root(
    canonical_root: &Path,
    raw_path: &str,
) -> Result<(String, PathBuf), ClaimLockError> {
    let (rel_posix, joined, _) = resolve_safe_repo_path_with_meta(canonical_root, raw_path, None)?;
    Ok((rel_posix, joined))
}

#[cfg(test)]
pub(crate) fn resolve_safe_repo_path_with_cache(
    canonical_root: &Path,
    raw_path: &str,
    dir_cache: Option<&VerifiedDirCache>,
) -> Result<(String, PathBuf), ClaimLockError> {
    let (rel_posix, joined, _) =
        resolve_safe_repo_path_with_meta(canonical_root, raw_path, dir_cache)?;
    Ok((rel_posix, joined))
}

pub(crate) fn resolve_target_for_extraction_with_cache(
    canonical_root: &Path,
    raw_path: &str,
    dir_cache: Option<&VerifiedDirCache>,
) -> Result<ResolvedExtractionTarget, ClaimLockError> {
    let parts = normalize_and_validate_segments(raw_path, PathValidationMode::DirectiveTarget)?;
    let part_refs: Vec<&str> = parts.iter().map(String::as_str).collect();
    let state = verify_containment_hop_by_hop(
        canonical_root,
        &part_refs,
        raw_path,
        dir_cache,
        PathValidationMode::DirectiveTarget,
    )?;
    Ok(ResolvedExtractionTarget {
        rel_posix: parts.join("/"),
        resolved_path: state.cur,
        broken_traversal: state.broken_traversal,
        case_mismatch: state.case_mismatch,
    })
}

fn resolve_physical_rel(
    canonical_root: &Path,
    state: &WalkState,
    rel_posix: &str,
) -> Option<String> {
    if state.broken_traversal {
        return None;
    }
    if let Some(actual) = state.canonical_rel.as_deref()
        && !actual.is_empty()
        && actual != rel_posix
    {
        return Some(actual.to_owned());
    }
    if state.hops == 0 {
        return None;
    }
    let phys = state
        .cur
        .strip_prefix(canonical_root)
        .ok()
        .and_then(path_to_posix)?;
    (!phys.is_empty() && phys != rel_posix).then_some(phys)
}

/// Scan-phase variant of [`resolve_safe_repo_path_with_cache`] that validates and normalizes
/// `raw_path` first, then memoizes filesystem containment keyed by canonical `rel_posix`.
/// Returns `(logical_rel_posix, ResolvedTargetPaths)` with any distinct physical path and
/// intermediate symlink hops traversed inside the repository.
/// Syntactic/oversized rejections return immediately without touching the cache.
#[cfg(test)]
pub(crate) fn resolve_directive_target_with_cache(
    canonical_root: &Path,
    raw_path: &str,
    dir_cache: Option<&VerifiedDirCache>,
) -> Result<(String, ResolvedTargetPaths), ClaimLockError> {
    resolve_directive_target_with_hops(canonical_root, raw_path, dir_cache)
        .map_err(|(err, _, _)| err)
}

pub(crate) type DirectiveTargetWithHopsResult =
    Result<(String, ResolvedTargetPaths), (ClaimLockError, Option<String>, Vec<String>)>;

/// Like [`resolve_directive_target_with_cache`], but on containment failure preserves the
/// normalized logical path and every intermediate in-repo symlink hop traversed before the error
/// so scoped `--changed-only` / `--base` checks still surface `[INVALID_TARGET]` symlink escapes.
pub(crate) fn resolve_directive_target_with_hops(
    canonical_root: &Path,
    raw_path: &str,
    dir_cache: Option<&VerifiedDirCache>,
) -> DirectiveTargetWithHopsResult {
    let parts = normalize_and_validate_segments(raw_path, PathValidationMode::DirectiveTarget)
        .map_err(|err| (err, None, Vec::new()))?;
    let rel_posix = parts.join("/");
    if let Some(cache) = dir_cache
        && let Some(hit) = cache.get_resolved_target(canonical_root, &rel_posix)
    {
        return match hit {
            Ok(resolved) => Ok((rel_posix, resolved)),
            Err((detail, hops)) => Err((
                ClaimLockError::invalid_target(raw_path, detail),
                Some(rel_posix),
                hops,
            )),
        };
    }
    let part_refs: Vec<&str> = parts.iter().map(String::as_str).collect();
    let check = verify_containment_hop_by_hop_with_hops(
        canonical_root,
        &part_refs,
        raw_path,
        dir_cache,
        PathValidationMode::DirectiveTarget,
    );
    let resolved = check.as_ref().ok().map(|state| ResolvedTargetPaths {
        physical: resolve_physical_rel(canonical_root, state, &rel_posix),
        symlink_hops: state.symlink_hops.clone(),
    });
    if let Some(cache) = dir_cache {
        match &check {
            Ok(_) => cache.insert_resolved_target(
                canonical_root.to_path_buf(),
                rel_posix.clone(),
                Ok(resolved.clone().unwrap_or_default()),
            ),
            Err((ClaimLockError::TargetResolution { detail, .. }, hops)) => cache
                .insert_resolved_target(
                    canonical_root.to_path_buf(),
                    rel_posix.clone(),
                    Err((detail.clone(), hops.clone())),
                ),
            Err(_) => {}
        }
    }
    match check {
        Ok(_) => Ok((rel_posix, resolved.unwrap_or_default())),
        Err((err, hops)) => Err((err, Some(rel_posix), hops)),
    }
}

pub(super) fn invalid_err<T>(raw: &str, detail: impl Into<String>) -> Result<T, ClaimLockError> {
    Err(ClaimLockError::invalid_target(raw, detail))
}

#[cfg(test)]
pub(crate) fn resolve_safe_repo_path_with_meta(
    canonical_root: &Path,
    raw_path: &str,
    dir_cache: Option<&VerifiedDirCache>,
) -> Result<(String, PathBuf, Option<fs::Metadata>), ClaimLockError> {
    resolve_repo_path_inner(
        canonical_root,
        raw_path,
        dir_cache,
        PathValidationMode::DirectiveTarget,
    )
}

/// Validates an already-walked repository-relative POSIX path without rewriting backslashes
/// into separators or applying directive-target byte/segment/drive rejections to real Unix files.
pub(crate) fn resolve_walked_repo_path_with_meta(
    canonical_root: &Path,
    rel_path: &str,
    dir_cache: Option<&VerifiedDirCache>,
) -> Result<(String, PathBuf, Option<fs::Metadata>), ClaimLockError> {
    resolve_repo_path_inner(
        canonical_root,
        rel_path,
        dir_cache,
        PathValidationMode::WalkedSource,
    )
}

fn normalize_and_validate_segments(
    raw_path: &str,
    mode: PathValidationMode,
) -> Result<Vec<String>, ClaimLockError> {
    if mode == PathValidationMode::DirectiveTarget && raw_path.len() > MAX_TARGET_PATH_BYTES {
        return invalid_err(
            raw_path,
            format!("target path exceeds maximum of {MAX_TARGET_PATH_BYTES} bytes"),
        );
    }
    if raw_path.is_empty() {
        return invalid_err(raw_path, "target path cannot be empty");
    }
    let reject_root = match mode {
        PathValidationMode::DirectiveTarget => {
            raw_path.starts_with('/')
                || raw_path.starts_with('\\')
                || is_windows_drive_path(raw_path)
        }
        PathValidationMode::WalkedSource => {
            #[cfg(windows)]
            {
                raw_path.starts_with('/')
                    || raw_path.starts_with('\\')
                    || is_windows_drive_path(raw_path)
            }
            #[cfg(not(windows))]
            {
                raw_path.starts_with('/')
            }
        }
    };
    if reject_root {
        return invalid_err(raw_path, "target path must be relative to repository root");
    }

    let unicode_norm = normalize_platform_path(raw_path);
    let split_input: Cow<'_, str> = match mode {
        PathValidationMode::DirectiveTarget => Cow::Owned(unicode_norm.replace('\\', "/")),
        PathValidationMode::WalkedSource => unicode_norm,
    };

    let mut parts: Vec<String> = Vec::new();
    for segment in split_input.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                return invalid_err(
                    raw_path,
                    "target path cannot traverse parent directories ('..')",
                );
            }
            seg => {
                if mode == PathValidationMode::DirectiveTarget
                    && parts.len() >= MAX_TARGET_PATH_SEGMENTS
                {
                    return invalid_err(
                        raw_path,
                        format!(
                            "target path exceeds maximum of {MAX_TARGET_PATH_SEGMENTS} segments"
                        ),
                    );
                }
                validate_hop_segment(OsStr::new(seg), raw_path, mode)?;
                parts.push(seg.to_owned());
            }
        }
    }
    if parts.is_empty() {
        return invalid_err(raw_path, "target path resolves to repository root");
    }
    Ok(parts)
}

fn resolve_repo_path_inner(
    canonical_root: &Path,
    raw_path: &str,
    dir_cache: Option<&VerifiedDirCache>,
    mode: PathValidationMode,
) -> Result<(String, PathBuf, Option<fs::Metadata>), ClaimLockError> {
    let parts = normalize_and_validate_segments(raw_path, mode)?;
    let part_refs: Vec<&str> = parts.iter().map(String::as_str).collect();
    let state =
        verify_containment_hop_by_hop(canonical_root, &part_refs, raw_path, dir_cache, mode)?;
    let rel_posix = parts.join("/");
    let mut joined = canonical_root.to_path_buf();
    joined.extend(&parts);
    Ok((rel_posix, joined, state.last_meta))
}

pub(crate) fn normalize_cli_path(
    repo_root: &Path,
    cwd: &Path,
    raw: &str,
) -> Result<String, ClaimLockError> {
    normalize_cli_path_with_physical(repo_root, cwd, raw).map(|(logical, _)| logical)
}

pub(crate) fn normalize_cli_path_with_physical(
    repo_root: &Path,
    cwd: &Path,
    raw: &str,
) -> Result<(String, Option<String>), ClaimLockError> {
    if raw.is_empty() {
        return invalid_err(raw, "path argument cannot be empty");
    }

    let canonical_root = canonicalize_repo_root(repo_root)?;
    let canonical_cwd = fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());

    let candidate = Path::new(raw);
    if is_windows_drive_relative(raw, candidate) {
        return invalid_err(raw, "Windows drive-relative paths are not supported");
    }
    let unfolded = if has_root_or_prefix(candidate) {
        strip_repo_prefix_without_deref(candidate, &canonical_root)
    } else if let Some(cwd_rel) = strip_repo_prefix_without_deref(&canonical_cwd, &canonical_root) {
        Some(cwd_rel.join(candidate))
    } else {
        strip_repo_prefix_without_deref(&canonical_cwd.join(candidate), &canonical_root)
    };
    let Some(unfolded) = unfolded else {
        return invalid_err(raw, "path escapes repository root");
    };

    #[cfg(windows)]
    let cli_mode = PathValidationMode::DirectiveTarget;
    #[cfg(not(windows))]
    let cli_mode = PathValidationMode::WalkedSource;

    let rel_path = if unfolded
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        resolve_cli_parent_dir_path(&canonical_root, raw, &unfolded, cli_mode)?
    } else {
        unfolded
    };

    let Some(rel) = path_to_posix(&rel_path) else {
        return invalid_err(raw, "path contains non-UTF-8 characters");
    };
    if rel.is_empty() {
        return Ok((String::new(), None));
    }
    let parts = normalize_and_validate_segments(&rel, cli_mode)?;
    let part_refs: Vec<&str> = parts.iter().map(String::as_str).collect();
    let state = verify_containment_hop_by_hop(&canonical_root, &part_refs, &rel, None, cli_mode)?;
    let norm = parts.join("/");
    let physical = resolve_physical_rel(&canonical_root, &state, &norm);
    Ok((norm, physical))
}

fn resolve_cli_parent_dir_path(
    canonical_root: &Path,
    raw: &str,
    unfolded: &Path,
    cli_mode: PathValidationMode,
) -> Result<PathBuf, ClaimLockError> {
    let mut pending = VecDeque::new();
    prepend_path_components(&mut pending, unfolded);
    // Preserve a trailing Normal segment (e.g. `../file_link`) without dereferencing it so
    // logical symlink names survive for scoped `check`/`refs` on broken_traversal bindings.
    let trailing_leaf = if pending.back().is_some_and(|c| c != ".." && c != ".") {
        pending.pop_back()
    } else {
        None
    };
    let ctx = ContainmentContext {
        canonical_root,
        raw_path: raw,
        dir_cache: None,
        mode: cli_mode,
        allow_repo_root: true,
    };
    let (verified, _) = verify_containment_steps(ctx, canonical_root.to_path_buf(), 0, pending)?;
    let mut rel = verified
        .strip_prefix(canonical_root)
        .map_err(|_| ClaimLockError::invalid_target(raw, "path escapes repository root"))?
        .to_path_buf();
    if let Some(leaf) = trailing_leaf {
        rel.push(leaf);
    }
    Ok(rel)
}

pub(crate) fn path_has_dir_prefix(candidate: &str, prefix: &str) -> bool {
    candidate
        .strip_prefix(prefix)
        .is_some_and(|rest| rest.starts_with('/'))
}

pub(super) fn is_git_segment_bytes(bytes: &[u8]) -> bool {
    let base = bytes.split(|&b| b == b':').next().unwrap_or(bytes);
    let mut end = base.len();
    while end > 0 && matches!(base[end - 1], b'.' | b' ') {
        end -= 1;
    }
    base[..end].eq_ignore_ascii_case(b".git")
}

pub(super) fn is_git_segment(seg: &str) -> bool {
    is_git_segment_bytes(seg.as_bytes())
}

fn is_windows_drive_bytes(bytes: &[u8]) -> bool {
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

pub(super) fn is_windows_drive_path(raw: &str) -> bool {
    is_windows_drive_bytes(raw.as_bytes())
}

#[cfg(any(windows, test))]
fn has_windows_forbidden_segment_chars(bytes: &[u8]) -> bool {
    bytes.contains(&b':') || bytes.ends_with(b".") || bytes.ends_with(b" ")
}

#[cfg(test)]
fn is_safe_path_segment(seg: &OsStr) -> bool {
    is_safe_path_segment_for_mode(seg, PathValidationMode::DirectiveTarget)
}

pub(super) fn is_safe_path_segment_for_mode(seg: &OsStr, mode: PathValidationMode) -> bool {
    let bytes = seg.as_encoded_bytes();
    if mode == PathValidationMode::DirectiveTarget && is_windows_drive_bytes(bytes) {
        return false;
    }
    #[cfg(windows)]
    if is_windows_drive_bytes(bytes) || has_windows_forbidden_segment_chars(bytes) {
        return false;
    }
    let mut comps = Path::new(seg).components();
    matches!(
        (comps.next(), comps.next()),
        (Some(Component::Normal(_)), None)
    )
}

fn is_windows_drive_relative(trimmed: &str, candidate: &Path) -> bool {
    if is_windows_drive_path(trimmed) && !candidate.is_absolute() {
        return true;
    }
    let mut has_prefix = false;
    let mut has_root = false;
    for comp in candidate.components() {
        match comp {
            Component::Prefix(_) => has_prefix = true,
            Component::RootDir => has_root = true,
            _ => {}
        }
    }
    has_prefix && !has_root
}

pub(super) fn path_to_posix(path: &Path) -> Option<String> {
    let mut parts = Vec::new();
    for c in path.components() {
        if let Component::Normal(os) = c {
            parts.push(os.to_str()?);
        }
    }
    Some(normalize_platform_path(&parts.join("/")).into_owned())
}

/// Strips `canonical_root` from `path` without dereferencing symlinks inside the repository
/// or folding `..`, while still matching Windows verbatim/NT prefixes (`\\?\`, `\??\`) and
/// OS-level ancestor symlinks (such as `/var` -> `/private/var` on macOS).
pub(super) fn strip_repo_prefix_without_deref(
    path: &Path,
    canonical_root: &Path,
) -> Option<PathBuf> {
    if let Ok(rel) = path.strip_prefix(canonical_root) {
        return Some(rel.to_path_buf());
    }
    let norm_path = normalize_windows_device_prefix(path);
    let norm_root = normalize_windows_device_prefix(canonical_root);
    if let Ok(rel) = norm_path.strip_prefix(&norm_root) {
        return Some(rel.to_path_buf());
    }
    let comps: Vec<Component<'_>> = norm_path.components().collect();
    let mut prefix = PathBuf::new();
    for (idx, comp) in comps.iter().enumerate() {
        if matches!(comp, Component::ParentDir) {
            break;
        }
        prefix.push(comp.as_os_str());
        if !matches!(comp, Component::Prefix(_))
            && fs::canonicalize(&prefix).is_ok_and(|canon| canon == canonical_root)
        {
            return Some(
                comps[(idx + 1)..]
                    .iter()
                    .copied()
                    .map(Component::as_os_str)
                    .collect(),
            );
        }
    }
    None
}

pub(super) fn normalize_windows_device_prefix(path: &Path) -> PathBuf {
    let Some(raw) = path.to_str() else {
        return path.to_path_buf();
    };
    if let Some(rest) = raw
        .strip_prefix(r"\\?\")
        .or_else(|| raw.strip_prefix(r"\??\"))
    {
        let bytes = rest.as_bytes();
        if bytes.len() >= 4
            && bytes[..3].eq_ignore_ascii_case(b"UNC")
            && matches!(bytes[3], b'\\' | b'/')
        {
            return PathBuf::from(format!(r"\\{}", &rest[4..]));
        }
        if is_windows_drive_path(rest) && bytes.get(2).is_some_and(|&b| b == b'\\' || b == b'/') {
            return PathBuf::from(rest);
        }
        if raw.starts_with(r"\??\") {
            return PathBuf::from(format!(r"\\?\{rest}"));
        }
    }
    path.to_path_buf()
}

#[cfg(test)]
#[path = "../../tests/unit/config/paths.rs"]
mod tests;
