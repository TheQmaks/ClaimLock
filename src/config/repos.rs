use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use crate::errors::ClaimLockError;
use crate::models::{Config, format_target};

use super::VerifiedDirCache;
use super::paths::{
    DirectiveTargetWithHopsResult, PathValidationMode, ResolvedExtractionTarget,
    ResolvedTargetPaths, normalize_and_validate_segments, normalize_cli_path_with_physical,
    resolve_directive_target_with_hops, resolve_target_for_extraction_with_cache,
};
use super::walk::list_git_changed_files;

const MAX_REPO_ALIAS_LEN: usize = 64;

/// Resolution state of a single `[repos]` mount configured in `.claimlock.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum MountedRepoState {
    Ready(PathBuf),
    Missing(String),
}

/// Validated multi-repo mount table loaded from `.claimlock.toml` `[repos]` (with optional
/// `CLAIMLOCK_REPO_<ALIAS>` environment overrides). Every mounted repository enforces full
/// hop-by-hop containment inside its own canonical root.
#[derive(Debug, Clone, Default)]
pub(crate) struct RepoMounts {
    mounts: BTreeMap<String, MountedRepoState>,
}

impl RepoMounts {
    pub(crate) fn from_config(
        canonical_root: &Path,
        config: &Config,
    ) -> Result<Self, ClaimLockError> {
        Self::from_config_with_env(canonical_root, config, |key| std::env::var(key).ok())
    }

    pub(crate) fn from_config_with_env(
        canonical_root: &Path,
        config: &Config,
        mut env_lookup: impl FnMut(&str) -> Option<String>,
    ) -> Result<Self, ClaimLockError> {
        let mut mounts = BTreeMap::new();
        for (alias, entry) in &config.repos {
            validate_repo_alias(alias).map_err(|msg| {
                ClaimLockError::Config(format!("invalid [repos] alias '{alias}': {msg}"))
            })?;
            let env_key = alias_env_var_name(alias);
            let env_override = env_lookup(&env_key).filter(|v| !v.trim().is_empty());
            let raw_path = env_override
                .as_deref()
                .unwrap_or_else(|| entry.path())
                .trim();
            if raw_path.trim().is_empty() {
                return Err(ClaimLockError::Config(format!(
                    "invalid [repos] entry '{alias}': path must not be empty"
                )));
            }
            let candidate = if Path::new(raw_path).is_absolute() {
                PathBuf::from(raw_path)
            } else {
                canonical_root.join(raw_path)
            };
            let state = match fs::metadata(&candidate) {
                Ok(meta) if meta.is_dir() => match fs::canonicalize(&candidate) {
                    Ok(canon) => MountedRepoState::Ready(canon),
                    Err(err) => MountedRepoState::Missing(format!(
                        "mounted repository '@{alias}' path '{raw_path}' failed to resolve: {err}"
                    )),
                },
                Ok(_) => MountedRepoState::Missing(format!(
                    "mounted repository '@{alias}' path '{raw_path}' is not a directory"
                )),
                Err(err) => MountedRepoState::Missing(format!(
                    "mounted repository '@{alias}' path '{raw_path}' not found ({err})"
                )),
            };
            mounts.insert(alias.clone(), state);
        }
        Ok(Self { mounts })
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.mounts.is_empty()
    }

    pub(crate) fn get(&self, alias: &str) -> Option<&MountedRepoState> {
        self.mounts.get(alias)
    }

    pub(crate) fn iter_ready(&self) -> impl Iterator<Item = (&str, &Path)> {
        self.mounts.iter().filter_map(|(alias, state)| match state {
            MountedRepoState::Ready(root) => Some((alias.as_str(), root.as_path())),
            MountedRepoState::Missing(_) => None,
        })
    }
}

pub(crate) fn validate_repo_alias(alias: &str) -> Result<(), String> {
    if alias.is_empty() || alias.len() > MAX_REPO_ALIAS_LEN {
        return Err(format!(
            "alias length must be between 1 and {MAX_REPO_ALIAS_LEN} characters"
        ));
    }
    let bytes = alias.as_bytes();
    if !bytes[0].is_ascii_alphanumeric() {
        return Err("alias must start with an ASCII letter or digit".to_owned());
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err("alias must match [a-zA-Z0-9][a-zA-Z0-9._-]*".to_owned());
    }
    Ok(())
}

/// Returns the environment variable override name (`CLAIMLOCK_REPO_<ALIAS>`) for a repo alias.
pub(crate) fn alias_env_var_name(alias: &str) -> String {
    let mut out = String::with_capacity("CLAIMLOCK_REPO_".len() + alias.len());
    out.push_str("CLAIMLOCK_REPO_");
    for ch in alias.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_uppercase());
        } else {
            out.push('_');
        }
    }
    out
}

/// Splits an `@alias/rel/path` (or bare `@alias`) string into `(alias, inner_rel_path)`.
pub(crate) fn split_repo_alias_path(raw: &str) -> Option<(&str, &str)> {
    let rest = raw.strip_prefix('@')?;
    if let Some(sep_idx) = rest.find(['/', '\\']) {
        let alias = &rest[..sep_idx];
        (!alias.is_empty()).then_some((alias, &rest[sep_idx + 1..]))
    } else {
        (!rest.is_empty()).then_some((rest, ""))
    }
}

fn prefix_alias(alias: &str, rel: &str) -> String {
    format!("@{alias}/{rel}")
}

/// Scan-phase directive target resolution supporting configured `@alias/...` external repo mounts.
pub(crate) fn resolve_directive_target_with_mounts(
    canonical_root: &Path,
    mounts: &RepoMounts,
    raw_path: &str,
    dir_cache: Option<&VerifiedDirCache>,
) -> DirectiveTargetWithHopsResult {
    if !mounts.is_empty()
        && let Some((alias, inner)) = split_repo_alias_path(raw_path)
        && let Some(state) = mounts.get(alias)
    {
        if inner.is_empty() {
            return Err((
                ClaimLockError::invalid_target(
                    raw_path,
                    format!("mounted repository '@{alias}' target must include a file path"),
                ),
                None,
                Vec::new(),
            ));
        }
        return match state {
            MountedRepoState::Ready(mount_root) => {
                match resolve_directive_target_with_hops(mount_root, inner, dir_cache) {
                    Ok((rel, resolved)) => Ok((
                        prefix_alias(alias, &rel),
                        ResolvedTargetPaths {
                            physical: resolved.physical.map(|p| prefix_alias(alias, &p)),
                            symlink_hops: resolved
                                .symlink_hops
                                .into_iter()
                                .map(|h| prefix_alias(alias, &h))
                                .collect(),
                        },
                    )),
                    Err((err, norm, hops)) => Err((
                        err,
                        norm.map(|n| prefix_alias(alias, &n)),
                        hops.into_iter().map(|h| prefix_alias(alias, &h)).collect(),
                    )),
                }
            }
            MountedRepoState::Missing(_) => {
                let parts =
                    normalize_and_validate_segments(inner, PathValidationMode::DirectiveTarget)
                        .map_err(|err| (err, None, Vec::new()))?;
                Ok((
                    prefix_alias(alias, &parts.join("/")),
                    ResolvedTargetPaths::default(),
                ))
            }
        };
    }
    resolve_directive_target_with_hops(canonical_root, raw_path, dir_cache)
}

/// Extraction-phase target resolution supporting configured `@alias/...` external repo mounts.
/// Returns `(ResolvedExtractionTarget, effective_canonical_root)` so file caches stay isolated
/// per mounted repository root.
pub(crate) fn resolve_target_for_extraction_with_mounts(
    canonical_root: &Path,
    mounts: &RepoMounts,
    raw_path: &str,
    selector: Option<&str>,
    dir_cache: Option<&VerifiedDirCache>,
) -> Result<(ResolvedExtractionTarget, PathBuf), ClaimLockError> {
    if !mounts.is_empty()
        && let Some((alias, inner)) = split_repo_alias_path(raw_path)
        && let Some(state) = mounts.get(alias)
    {
        if inner.is_empty() {
            return Err(ClaimLockError::invalid_target(
                format_target(raw_path, selector),
                format!("mounted repository '@{alias}' target must include a file path"),
            ));
        }
        return match state {
            MountedRepoState::Ready(mount_root) => {
                let mut resolved =
                    resolve_target_for_extraction_with_cache(mount_root, inner, dir_cache)?;
                resolved.rel_posix = prefix_alias(alias, &resolved.rel_posix);
                Ok((resolved, mount_root.clone()))
            }
            MountedRepoState::Missing(detail) => Err(ClaimLockError::broken_target(
                format_target(raw_path, selector),
                detail.clone(),
            )),
        };
    }
    let resolved = resolve_target_for_extraction_with_cache(canonical_root, raw_path, dir_cache)?;
    Ok((resolved, canonical_root.to_path_buf()))
}

/// Returns `true` when `norm_path` refers to the root of a configured mount (`@alias` with no
/// inner file path).
pub(crate) fn is_bare_mount_root(mounts: &RepoMounts, norm_path: &str) -> bool {
    !mounts.is_empty()
        && split_repo_alias_path(norm_path)
            .is_some_and(|(alias, inner)| inner.is_empty() && mounts.get(alias).is_some())
}

/// Resolves a logical path (either local `rel` or mounted `@alias/inner`) to its filesystem path
/// under either `canonical_root` or the configured mount root.
#[cfg(target_os = "macos")]
pub(crate) fn resolve_mount_fs_path(
    canonical_root: &Path,
    mounts: &RepoMounts,
    rel: &str,
) -> PathBuf {
    if !mounts.is_empty()
        && let Some((alias, inner)) = split_repo_alias_path(rel)
        && !inner.is_empty()
        && let Some(MountedRepoState::Ready(mount_root)) = mounts.get(alias)
    {
        return mount_root.join(inner);
    }
    canonical_root.join(rel)
}

/// Probes an unquoted CLI target that starts with a configured `@alias/` prefix for existing
/// filenames containing `#` inside a ready mounted repository (matching local `#`-probe rules).
pub(crate) fn probe_existing_mount_target<'a>(
    mounts: &RepoMounts,
    raw: &'a str,
    max_probes: usize,
) -> Option<(String, Option<String>, Option<&'a str>)> {
    if mounts.is_empty() {
        return None;
    }
    let (alias, inner) = split_repo_alias_path(raw)?;
    let MountedRepoState::Ready(mount_root) = mounts.get(alias)? else {
        return None;
    };
    let probe = |cand: &str| -> Option<(String, Option<String>)> {
        if cand.is_empty() {
            return None;
        }
        let (norm, phys) = normalize_cli_path_with_physical(mount_root, mount_root, cand).ok()?;
        if norm.is_empty() {
            return None;
        }
        fs::symlink_metadata(mount_root.join(&norm))
            .is_ok()
            .then_some((
                prefix_alias(alias, &norm),
                phys.map(|p| prefix_alias(alias, &p)),
            ))
    };
    if let Some((norm, phys)) = probe(inner) {
        return Some((norm, phys, None));
    }
    for (hash_idx, _) in inner.rmatch_indices('#').take(max_probes) {
        let path_part = &inner[..hash_idx];
        let sel_part = &inner[hash_idx + 1..];
        if let Some((norm, phys)) = probe(path_part) {
            let selector = (!sel_part.is_empty()).then_some(sel_part);
            return Some((norm, phys, selector));
        }
    }
    None
}

fn is_missing_git_revision_error(err: &ClaimLockError) -> bool {
    matches!(err, ClaimLockError::Git(msg) if msg.contains("git diff") && (
        msg.contains("unknown revision")
            || msg.contains("bad revision")
            || msg.contains("ambiguous argument")
            || msg.contains("Invalid symmetric difference")
    ))
}

/// Collects git-changed files across every ready mounted repository whose mount directory lies
/// inside a git working tree (including mounted subdirectories), prefixing paths with `@alias/`.
pub(crate) fn collect_mount_git_changed_files(
    mounts: &RepoMounts,
    base_ref: Option<&str>,
    changed: &mut BTreeSet<String>,
) -> Result<(), ClaimLockError> {
    for (alias, mount_root) in mounts.iter_ready() {
        if !mount_root
            .ancestors()
            .any(|a| fs::symlink_metadata(a.join(".git")).is_ok())
        {
            continue;
        }
        let mount_changed = match list_git_changed_files(mount_root, base_ref) {
            Ok(files) => files,
            Err(err) if base_ref.is_some() && is_missing_git_revision_error(&err) => {
                BTreeSet::new()
            }
            Err(err) => return Err(err),
        };
        for rel in mount_changed {
            changed.insert(prefix_alias(alias, &rel));
        }
    }
    Ok(())
}

/// Normalizes a CLI path or target path that references a configured `@alias` or `@alias/subpath`.
/// Returns `None` when `raw` does not refer to a configured mount alias.
pub(crate) fn normalize_cli_mount_path(
    mounts: &RepoMounts,
    raw: &str,
) -> Option<Result<(String, Option<String>), ClaimLockError>> {
    if mounts.is_empty() {
        return None;
    }
    let (alias, inner) = split_repo_alias_path(raw)?;
    let state = mounts.get(alias)?;
    let trimmed_inner = inner.trim_end_matches(['/', '\\']);
    if trimmed_inner.is_empty() || trimmed_inner == "." {
        return Some(Ok((format!("@{alias}"), None)));
    }
    Some(match state {
        MountedRepoState::Ready(mount_root) => {
            normalize_cli_path_with_physical(mount_root, mount_root, trimmed_inner).map(
                |(rel, phys)| {
                    if rel.is_empty() {
                        (format!("@{alias}"), None)
                    } else {
                        (
                            prefix_alias(alias, &rel),
                            phys.map(|p| prefix_alias(alias, &p)),
                        )
                    }
                },
            )
        }
        MountedRepoState::Missing(_) => {
            normalize_and_validate_segments(trimmed_inner, PathValidationMode::DirectiveTarget).map(
                |parts| {
                    if parts.is_empty() {
                        (format!("@{alias}"), None)
                    } else {
                        (prefix_alias(alias, &parts.join("/")), None)
                    }
                },
            )
        }
    })
}

#[cfg(test)]
#[path = "../../tests/unit/config/repos.rs"]
mod tests;
