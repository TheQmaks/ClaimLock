use std::borrow::Cow;
use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::path::Path;
#[cfg(target_os = "macos")]
use std::path::PathBuf;
#[cfg(target_os = "macos")]
use std::sync::OnceLock;

#[cfg(target_os = "macos")]
use crate::config::resolve_mount_fs_path;
use crate::config::{
    RepoMounts, collect_mount_git_changed_files, is_bare_mount_root, list_git_changed_files,
    normalize_cli_mount_path, normalize_cli_path_with_physical, path_has_dir_prefix,
    probe_existing_mount_target,
};
use crate::errors::ClaimLockError;
use crate::extractors::is_markdown_path;
use crate::extractors::languages::{
    LanguageId, language_for_path, normalize_java_overload_selector_qualified,
};
use crate::extractors::markdown_text::parse_markdown_selector;
use crate::extractors::treesitter::{DepFilterStrip, strip_dep_filter_base};
use crate::models::format_target;

use super::CheckOptions;

const MAX_CLI_TARGET_HASH_PROBES: usize = 8;

#[cfg(test)]
pub(super) fn target_matches_query(
    binding_target: &str,
    query_path: &str,
    query_selector: Option<&str>,
    exact: bool,
) -> bool {
    let (b_path, b_sel) = split_target(binding_target);
    target_parts_match_query(&b_path, b_sel, query_path, query_selector, exact)
}

pub(super) fn target_parts_match_query(
    b_path: &str,
    b_sel: Option<&str>,
    query_path: &str,
    query_selector: Option<&str>,
    exact: bool,
) -> bool {
    let q_path = query_path.trim_end_matches('/');

    if exact {
        return b_path == q_path && b_sel == query_selector;
    }

    let Some(q_sel) = query_selector else {
        if q_path.is_empty() {
            return true;
        }
        return b_path == q_path || path_has_dir_prefix(b_path, q_path);
    };

    if b_path != q_path {
        return false;
    }

    let Some(b_sel) = b_sel else {
        // Whole-file binding encompasses any selector inside that file.
        return true;
    };

    if is_markdown_path(b_path) {
        return markdown_selectors_match(b_sel, q_sel);
    }

    if b_sel == q_sel || selector_encompasses(b_sel, q_sel) || selector_encompasses(q_sel, b_sel) {
        return true;
    }

    let b_sel = if matches!(strip_dep_filter_base(q_sel), DepFilterStrip::None)
        && let DepFilterStrip::Symbol(base) = strip_dep_filter_base(b_sel)
    {
        if base == q_sel || selector_encompasses(base, q_sel) || selector_encompasses(q_sel, base) {
            return true;
        }
        base
    } else {
        b_sel
    };

    if language_for_path(b_path) == Some(LanguageId::Java) {
        return java_overload_selectors_match(b_sel, q_sel);
    }

    if language_for_path(b_path) == Some(LanguageId::Rust) {
        return rust_selectors_match(b_sel, q_sel);
    }

    false
}

fn rust_selectors_match(b_sel: &str, q_sel: &str) -> bool {
    let b_dot = b_sel.replace("::", ".");
    let q_dot = q_sel.replace("::", ".");
    if b_dot == q_dot
        || selector_encompasses(&b_dot, &q_dot)
        || selector_encompasses(&q_dot, &b_dot)
    {
        return true;
    }
    let strip_trait = |sel: &str| -> Option<String> {
        if let Some((left, member)) = sel.rsplit_once('.') {
            let (ty, _) = left.rsplit_once("::")?;
            return Some(format!("{}.{member}", ty.replace("::", ".")));
        }
        let (left, member) = sel.rsplit_once("::")?;
        let (ty, trait_seg) = left.rsplit_once("::")?;
        trait_seg
            .starts_with(|c: char| c.is_ascii_uppercase())
            .then(|| format!("{}.{member}", ty.replace("::", ".")))
    };
    strip_trait(b_sel).as_deref() == Some(q_dot.as_str())
        || strip_trait(q_sel).as_deref() == Some(b_dot.as_str())
}

fn java_overload_selectors_match(b_sel: &str, q_sel: &str) -> bool {
    let (Some(b_norm), Some(q_norm)) = (
        normalize_java_overload_selector_qualified(b_sel),
        normalize_java_overload_selector_qualified(q_sel),
    ) else {
        return false;
    };
    let (Some((b_head, b_params)), Some((q_head, q_params))) =
        (split_java_overload(&b_norm), split_java_overload(&q_norm))
    else {
        return false;
    };
    if b_head != q_head {
        return false;
    }
    if b_params.is_empty() || q_params.is_empty() {
        return b_params == q_params;
    }
    let mut b_iter = b_params.split(',');
    let mut q_iter = q_params.split(',');
    loop {
        match (b_iter.next(), q_iter.next()) {
            (Some(bp), Some(qp)) => {
                if !java_param_types_match(bp, qp) {
                    return false;
                }
            }
            (None, None) => return true,
            _ => return false,
        }
    }
}

fn split_java_overload(norm: &str) -> Option<(&str, &str)> {
    let (head, rest) = norm.split_once('(')?;
    let params = rest.strip_suffix(')')?;
    Some((head, params))
}

fn java_param_types_match(bp: &str, qp: &str) -> bool {
    if bp == qp {
        return true;
    }
    let (b_base, b_varargs) = match bp.strip_suffix("...") {
        Some(rest) => (rest, true),
        None => (bp, false),
    };
    let (q_base, q_varargs) = match qp.strip_suffix("...") {
        Some(rest) => (rest, true),
        None => (qp, false),
    };
    if b_varargs != q_varargs || b_base.is_empty() || q_base.is_empty() {
        return false;
    }
    ends_with_dot_segment(b_base, q_base) || ends_with_dot_segment(q_base, b_base)
}

fn ends_with_dot_segment(full: &str, suffix: &str) -> bool {
    full.strip_suffix(suffix)
        .is_some_and(|prefix| prefix.ends_with('.'))
}

fn markdown_selectors_match(b_sel: &str, q_sel: &str) -> bool {
    let (Some(b_segs), Some(q_segs)) = (
        parse_markdown_selector(b_sel),
        parse_markdown_selector(q_sel),
    ) else {
        return b_sel == q_sel;
    };
    let b_norm = b_segs.join("/");
    let q_norm = q_segs.join("/");
    b_norm == q_norm
        || selector_encompasses(&b_norm, &q_norm)
        || selector_encompasses(&q_norm, &b_norm)
        || b_segs.ends_with(&q_segs)
        || q_segs.ends_with(&b_segs)
}

pub(super) struct PathScope {
    paths: Vec<String>,
    lookup: HashSet<String>,
}

impl PathScope {
    fn from_paths(paths: Vec<String>) -> Self {
        let lookup = paths.iter().cloned().collect();
        Self { paths, lookup }
    }

    pub(super) fn as_slice(&self) -> &[String] {
        &self.paths
    }

    pub(super) fn contains(&self, candidate: &str) -> bool {
        path_in_scope(candidate, &self.lookup)
    }
}

struct GitChangedScope {
    files: BTreeSet<String>,
    dirs: HashSet<String>,
    #[cfg(target_os = "macos")]
    canonical_root: Option<PathBuf>,
    #[cfg(target_os = "macos")]
    mounts: RepoMounts,
    #[cfg(target_os = "macos")]
    symlink_inodes: OnceLock<HashSet<(u64, u64)>>,
}

impl GitChangedScope {
    fn from_paths(paths: BTreeSet<String>) -> Self {
        let mut files = BTreeSet::new();
        let mut dirs = HashSet::new();
        for path in paths {
            if let Some(dir) = path.strip_suffix('/') {
                if !dir.is_empty() {
                    dirs.insert(dir.to_owned());
                }
            } else {
                files.insert(path);
            }
        }
        Self {
            files,
            dirs,
            #[cfg(target_os = "macos")]
            canonical_root: None,
            #[cfg(target_os = "macos")]
            mounts: RepoMounts::default(),
            #[cfg(target_os = "macos")]
            symlink_inodes: OnceLock::new(),
        }
    }

    #[cfg(target_os = "macos")]
    fn with_canonical_root(mut self, canonical_root: PathBuf, mounts: RepoMounts) -> Self {
        self.canonical_root = Some(canonical_root);
        self.mounts = mounts;
        self
    }

    fn is_empty(&self) -> bool {
        self.files.is_empty() && self.dirs.is_empty()
    }

    fn contains(&self, candidate: &str) -> bool {
        if self.files.contains(candidate) {
            return true;
        }
        let mut cur = candidate;
        while let Some((parent, _)) = cur.rsplit_once('/') {
            // Check both `dirs` (trailing `/`) and `files` (changed dir symlinks / submodules).
            if self.dirs.contains(parent) || self.files.contains(parent) {
                return true;
            }
            cur = parent;
        }
        false
    }

    fn matches_hop(&self, hop: &str) -> bool {
        #[cfg(target_os = "macos")]
        {
            self.contains(hop)
                || self.canonical_root.as_deref().is_some_and(|root| {
                    let inodes = self.symlink_inodes.get_or_init(|| {
                        collect_macos_symlink_inodes(root, &self.mounts, self.files.iter())
                    });
                    !inodes.is_empty()
                        && macos_path_matches_symlink_inode(root, &self.mounts, hop, inodes)
                })
        }
        #[cfg(not(target_os = "macos"))]
        {
            self.contains(hop)
        }
    }
}

#[cfg(target_os = "macos")]
fn collect_macos_symlink_inodes<'a>(
    root: &Path,
    mounts: &RepoMounts,
    paths: impl IntoIterator<Item = &'a String>,
) -> HashSet<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let mut inodes = HashSet::new();
    for rel in paths {
        let fs_path = resolve_mount_fs_path(root, mounts, rel);
        if let Ok(meta) = fs::symlink_metadata(&fs_path)
            && meta.file_type().is_symlink()
        {
            inodes.insert((meta.dev(), meta.ino()));
        }
    }
    inodes
}

#[cfg(target_os = "macos")]
fn macos_path_matches_symlink_inode(
    root: &Path,
    mounts: &RepoMounts,
    rel: &str,
    inodes: &HashSet<(u64, u64)>,
) -> bool {
    use std::os::unix::fs::MetadataExt;
    let fs_path = resolve_mount_fs_path(root, mounts, rel);
    fs::symlink_metadata(&fs_path).is_ok_and(|meta| {
        meta.file_type().is_symlink() && inodes.contains(&(meta.dev(), meta.ino()))
    })
}

pub(super) struct CheckScope {
    path_filters: Option<PathScope>,
    git_changed: Option<GitChangedScope>,
    #[cfg(target_os = "macos")]
    canonical_root: PathBuf,
    #[cfg(target_os = "macos")]
    mounts: RepoMounts,
    #[cfg(target_os = "macos")]
    path_symlink_inodes: OnceLock<HashSet<(u64, u64)>>,
}

impl CheckScope {
    pub(super) fn build(
        repo_root: &Path,
        cwd: &Path,
        mounts: &RepoMounts,
        opts: &CheckOptions,
    ) -> Result<Self, ClaimLockError> {
        let path_filters = normalize_scope_paths_with_mounts(repo_root, cwd, mounts, &opts.paths)?;
        #[cfg(target_os = "macos")]
        let canonical_root =
            fs::canonicalize(repo_root).unwrap_or_else(|_| repo_root.to_path_buf());
        let git_changed = if opts.changed_only || opts.base_ref.is_some() {
            let mut changed = list_git_changed_files(repo_root, opts.base_ref.as_deref())?;
            collect_mount_git_changed_files(mounts, opts.base_ref.as_deref(), &mut changed)?;
            let scope = GitChangedScope::from_paths(changed);
            #[cfg(target_os = "macos")]
            let scope = scope.with_canonical_root(canonical_root.clone(), mounts.clone());
            Some(scope)
        } else {
            None
        };
        Ok(Self {
            path_filters,
            git_changed,
            #[cfg(target_os = "macos")]
            canonical_root,
            #[cfg(target_os = "macos")]
            mounts: mounts.clone(),
            #[cfg(target_os = "macos")]
            path_symlink_inodes: OnceLock::new(),
        })
    }

    pub(super) fn matches_source(&self, source: &str) -> bool {
        let path_ok = matches_optional_scope(source, self.path_filters.as_ref());
        let git_ok = self
            .git_changed
            .as_ref()
            .is_none_or(|changed| changed.contains(source));
        path_ok && git_ok
    }

    pub(super) fn matches_union(
        &self,
        source: &str,
        target_path: &str,
        resolved_target_path: Option<&str>,
        symlink_hops: &[String],
    ) -> bool {
        let path_ok = self.path_filters.as_ref().is_none_or(|scope| {
            scope.contains(source)
                || scope.contains(target_path)
                || resolved_target_path.is_some_and(|phys| scope.contains(phys))
                || symlink_hops.iter().any(|hop| {
                    #[cfg(target_os = "macos")]
                    {
                        self.path_scope_matches_hop(scope, hop)
                    }
                    #[cfg(not(target_os = "macos"))]
                    {
                        scope.contains(hop)
                    }
                })
        });
        let git_ok = self.git_changed.as_ref().is_none_or(|changed| {
            changed.contains(source)
                || changed.contains(target_path)
                || resolved_target_path.is_some_and(|phys| changed.contains(phys))
                || symlink_hops.iter().any(|hop| changed.matches_hop(hop))
        });
        path_ok && git_ok
    }

    #[cfg(target_os = "macos")]
    fn path_scope_matches_hop(&self, scope: &PathScope, hop: &str) -> bool {
        if scope.contains(hop) {
            return true;
        }
        let inodes = self.path_symlink_inodes.get_or_init(|| {
            collect_macos_symlink_inodes(
                &self.canonical_root,
                &self.mounts,
                scope.as_slice().iter(),
            )
        });
        !inodes.is_empty()
            && macos_path_matches_symlink_inode(&self.canonical_root, &self.mounts, hop, inodes)
    }

    /// Returns an empty scan list (`Some(Vec::new())`) when git reports zero changed files,
    /// since no binding can match an empty changed-file set. Otherwise returns `None` for a
    /// full repository scan so scoped `check` and `--strict` never miss unlocked or broken
    /// reverse-dependents outside the lockfile.
    pub(super) fn compute_scan_paths(&self) -> Option<Vec<String>> {
        if self
            .git_changed
            .as_ref()
            .is_some_and(GitChangedScope::is_empty)
        {
            Some(Vec::new())
        } else {
            None
        }
    }
}

pub(super) fn normalize_scope_paths(
    repo_root: &Path,
    cwd: &Path,
    raw_paths: &[String],
) -> Result<Option<PathScope>, ClaimLockError> {
    normalize_scope_paths_with_mounts(repo_root, cwd, &RepoMounts::default(), raw_paths)
}

pub(super) fn normalize_scope_paths_with_mounts(
    repo_root: &Path,
    cwd: &Path,
    mounts: &RepoMounts,
    raw_paths: &[String],
) -> Result<Option<PathScope>, ClaimLockError> {
    if raw_paths.is_empty() {
        return Ok(None);
    }
    let mut normalized = Vec::with_capacity(raw_paths.len());
    let mut covers_repo_root = false;
    for raw in raw_paths {
        let (rel, phys) = match normalize_cli_mount_path(mounts, raw) {
            Some(res) => res?,
            None => normalize_cli_path_with_physical(repo_root, cwd, raw)?,
        };
        if rel.is_empty() {
            covers_repo_root = true;
        } else {
            normalized.push(rel);
            if let Some(p) = phys {
                normalized.push(p);
            }
        }
    }
    if covers_repo_root {
        Ok(None)
    } else {
        Ok(Some(PathScope::from_paths(normalized)))
    }
}

pub(super) fn resolve_cli_target<'a>(
    repo_root: &Path,
    cwd: &Path,
    mounts: &RepoMounts,
    raw: &'a str,
) -> Result<(String, Option<String>, Option<&'a str>), ClaimLockError> {
    let normalize_part = |part: &str| match normalize_cli_mount_path(mounts, part) {
        Some(res) => res,
        None => normalize_cli_path_with_physical(repo_root, cwd, part),
    };
    if raw.starts_with('"') {
        let (path_part, selector) = parse_quoted_target(raw)
            .map_err(|detail| ClaimLockError::invalid_target(raw, detail))?;
        let (norm_path, phys_path) = normalize_part(&path_part)?;
        return Ok((norm_path, phys_path, selector));
    }
    if !raw.contains('#') {
        let (norm_path, phys_path) = normalize_part(raw)?;
        return Ok((norm_path, phys_path, None));
    }
    if let Some(probed) = probe_existing_mount_target(mounts, raw, MAX_CLI_TARGET_HASH_PROBES) {
        return Ok(probed);
    }
    let (mount_path_part, mount_selector) = split_unquoted_target(raw);
    if let Some(mount_res) = normalize_cli_mount_path(mounts, mount_path_part) {
        let (norm_path, phys_path) = mount_res?;
        return Ok((norm_path, phys_path, mount_selector));
    }
    // Unquoted CLI targets containing `#` may be real filenames (`docs/c#.md`, `#readme.md`)
    // with or without a `#selector`; prefer the longest existing verified repo path.
    let canonical_root = fs::canonicalize(repo_root).unwrap_or_else(|_| repo_root.to_path_buf());
    if let Some((norm, phys)) = probe_existing_repo_path(repo_root, &canonical_root, cwd, raw) {
        return Ok((norm, phys, None));
    }
    for (hash_idx, _) in raw.rmatch_indices('#').take(MAX_CLI_TARGET_HASH_PROBES) {
        let path_part = &raw[..hash_idx];
        let sel_part = &raw[hash_idx + 1..];
        if let Some((norm, phys)) =
            probe_existing_repo_path(repo_root, &canonical_root, cwd, path_part)
        {
            let selector = (!sel_part.is_empty()).then_some(sel_part);
            return Ok((norm, phys, selector));
        }
    }
    let (path_part, selector) = split_unquoted_target(raw);
    let (norm_path, phys_path) = normalize_part(path_part)?;
    Ok((norm_path, phys_path, selector))
}

fn probe_existing_repo_path(
    repo_root: &Path,
    canonical_root: &Path,
    cwd: &Path,
    candidate: &str,
) -> Option<(String, Option<String>)> {
    if candidate.is_empty() {
        return None;
    }
    let (norm, phys) = normalize_cli_path_with_physical(repo_root, cwd, candidate).ok()?;
    if norm.is_empty() {
        return None;
    }
    fs::symlink_metadata(canonical_root.join(&norm))
        .is_ok()
        .then_some((norm, phys))
}

pub(super) struct TargetFilter {
    logical: String,
    physical: Option<String>,
}

impl TargetFilter {
    #[cfg(test)]
    pub(super) fn exact(target: &str) -> Self {
        Self {
            logical: target.to_owned(),
            physical: None,
        }
    }

    pub(super) fn matches(&self, logical_target: &str, physical_target: Option<&str>) -> bool {
        logical_target == self.logical
            || self.physical.as_deref() == Some(logical_target)
            || physical_target
                .is_some_and(|p| p == self.logical || self.physical.as_deref() == Some(p))
    }
}

pub(super) fn normalize_target_arg(
    repo_root: &Path,
    cwd: &Path,
    mounts: &RepoMounts,
    raw: &str,
) -> Result<TargetFilter, ClaimLockError> {
    let (norm_path, phys_path, selector) = resolve_cli_target(repo_root, cwd, mounts, raw)?;
    if norm_path.is_empty() || is_bare_mount_root(mounts, &norm_path) {
        return Err(ClaimLockError::invalid_target(
            raw,
            "target path resolves to repository root",
        ));
    }
    Ok(TargetFilter {
        logical: format_target(&norm_path, selector),
        physical: phys_path.map(|p| format_target(&p, selector)),
    })
}

pub(super) fn matches_optional_scope(candidate: &str, scope: Option<&PathScope>) -> bool {
    scope.is_none_or(|paths| paths.contains(candidate))
}

fn path_in_scope(candidate: &str, scope: &HashSet<String>) -> bool {
    let mut cur = candidate;
    loop {
        if scope.contains(cur) {
            return true;
        }
        let Some((parent, _)) = cur.rsplit_once('/') else {
            return false;
        };
        cur = parent;
    }
}

fn split_unquoted_target(target: &str) -> (&str, Option<&str>) {
    match target.split_once('#') {
        Some((path, sel)) if !sel.is_empty() => (path, Some(sel)),
        Some((path, _)) => (path, None),
        None => (target, None),
    }
}

fn parse_quoted_target(input: &str) -> Result<(Cow<'_, str>, Option<&str>), &'static str> {
    let after_open = input
        .strip_prefix('"')
        .ok_or("expected opening quote in target path")?;
    let mut escaped: Option<String> = None;
    let mut chars = after_open.char_indices();
    let mut close_idx = None;
    while let Some((idx, ch)) = chars.next() {
        if ch == '\\' {
            let Some((_, next)) = chars.next() else {
                return Err("unterminated escape in quoted target path");
            };
            escaped
                .get_or_insert_with(|| after_open[..idx].to_owned())
                .push(next);
        } else if ch == '"' {
            close_idx = Some(idx);
            break;
        } else if let Some(buf) = escaped.as_mut() {
            buf.push(ch);
        }
    }
    let Some(end_quote) = close_idx else {
        return Err("unclosed quote in target path");
    };
    let path = match escaped {
        Some(buf) => Cow::Owned(buf),
        None => Cow::Borrowed(&after_open[..end_quote]),
    };
    let rest = &after_open[end_quote + 1..];
    if rest.is_empty() {
        Ok((path, None))
    } else if let Some(sel) = rest.strip_prefix('#') {
        Ok((path, (!sel.is_empty()).then_some(sel)))
    } else {
        Err("expected end of target or '#' after quoted target path")
    }
}

pub(super) fn split_target(target: &str) -> (Cow<'_, str>, Option<&str>) {
    if target.starts_with('"')
        && let Ok(parsed) = parse_quoted_target(target)
    {
        return parsed;
    }
    let (path, sel) = split_unquoted_target(target);
    (Cow::Borrowed(path), sel)
}

fn selector_encompasses(parent: &str, child: &str) -> bool {
    let Some(rest) = child.strip_prefix(parent) else {
        return false;
    };
    rest.starts_with('.')
        || rest.starts_with("::")
        || rest.starts_with('/')
        || rest.starts_with('[')
        || rest.starts_with('(')
}

#[cfg(test)]
#[path = "../../tests/unit/engine/scope.rs"]
mod tests;
