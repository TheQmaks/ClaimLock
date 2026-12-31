mod containment;
mod gitignore;
mod global_gitignore;
mod paths;
mod repos;
mod walk;

#[cfg(test)]
#[path = "../../tests/unit/config/mod.rs"]
pub(crate) mod tests;

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::hash::{Hash, Hasher};
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
#[cfg(any(target_os = "macos", windows))]
use std::sync::Arc;
use std::sync::RwLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::errors::ClaimLockError;
use crate::extractors::structured::{TomlPrescanLimits, parse_bounded_toml};
use crate::lockfile::LOCKFILE_NAME;
use crate::models::{Config, MAX_ALLOWED_FILE_BYTES};

#[cfg(test)]
pub(crate) use self::paths::resolve_directive_target_with_cache;
#[cfg(all(test, unix))]
pub(crate) use self::paths::resolve_target_for_extraction_with_cache;
pub(crate) use self::paths::{
    ResolvedExtractionTarget, ResolvedTargetPaths, canonicalize_repo_root, normalize_cli_path,
    normalize_cli_path_with_physical, path_has_dir_prefix, resolve_safe_cli_repo_path,
    resolve_walked_repo_path_with_meta,
};
use self::paths::{is_git_segment, normalize_platform_path, path_to_posix};
#[cfg(target_os = "macos")]
pub(crate) use self::repos::resolve_mount_fs_path;
pub(crate) use self::repos::{
    RepoMounts, alias_env_var_name, collect_mount_git_changed_files, is_bare_mount_root,
    normalize_cli_mount_path, probe_existing_mount_target, resolve_directive_target_with_mounts,
    resolve_target_for_extraction_with_mounts, validate_repo_alias,
};
pub(crate) use self::walk::{list_git_changed_files, list_repo_files_scoped};

pub(crate) const CONFIG_FILE_NAME: &str = ".claimlock.toml";
const MAX_METADATA_FILE_BYTES: usize = 1024 * 1024;
const MAX_SYMLINK_HOPS: usize = 40;
const MAX_VERIFIED_DIR_CACHE_ENTRIES: usize = 100_000;
const VERIFIED_DIR_CACHE_SHARDS: usize = 16;
const MAX_VERIFIED_DIR_CACHE_ENTRIES_PER_SHARD: usize =
    MAX_VERIFIED_DIR_CACHE_ENTRIES / VERIFIED_DIR_CACHE_SHARDS;
const MAX_RESOLVED_CACHE_BYTES: usize = 16 * 1024 * 1024;

pub(super) type CachedTargetErr = (String, Vec<String>);
type ResolvedTargetMap = HashMap<(PathBuf, String), Result<ResolvedTargetPaths, CachedTargetErr>>;
type PrefixCacheMap = HashMap<(PathBuf, PathBuf), Result<CachedPrefixState, CachedTargetErr>>;
#[cfg(any(target_os = "macos", windows))]
type DirEntryNamesMap = HashMap<PathBuf, Arc<DirEntryNames>>;

#[cfg(any(target_os = "macos", windows))]
#[derive(Debug, Default)]
pub(super) struct DirEntryNames {
    pub(super) exact: HashSet<String>,
    #[cfg(target_os = "macos")]
    pub(super) by_ino: HashMap<u64, Vec<String>>,
    #[cfg(windows)]
    pub(super) folded: HashMap<String, String>,
}

#[derive(Debug, Clone)]
pub(super) struct CachedPrefixState {
    pub(super) cur: PathBuf,
    pub(super) cur_depth: usize,
    pub(super) hops: usize,
    pub(super) steps: usize,
    pub(super) missing_depth: usize,
    pub(super) cur_is_non_dir: bool,
    pub(super) broken_traversal: bool,
    pub(super) case_mismatch: bool,
    pub(super) symlink_hops: Vec<String>,
}

/// Thread-safe sharded cache of verified real (non-symlink) ancestor directories, resolved
/// symlinked/missing ancestor prefixes, and scan-time normalized directive targets inside a
/// canonical repository root.
#[derive(Debug)]
pub(crate) struct VerifiedDirCache {
    shards: [RwLock<HashSet<PathBuf>>; VERIFIED_DIR_CACHE_SHARDS],
    dir_prefixes: [RwLock<PrefixCacheMap>; VERIFIED_DIR_CACHE_SHARDS],
    resolved_targets: [RwLock<ResolvedTargetMap>; VERIFIED_DIR_CACHE_SHARDS],
    #[cfg(any(target_os = "macos", windows))]
    dir_entry_names: [RwLock<DirEntryNamesMap>; VERIFIED_DIR_CACHE_SHARDS],
    max_cached_depth: AtomicUsize,
    max_prefix_depth: AtomicUsize,
    cached_bytes: AtomicUsize,
}

impl Default for VerifiedDirCache {
    fn default() -> Self {
        Self::new()
    }
}

impl VerifiedDirCache {
    pub(crate) fn new() -> Self {
        Self {
            shards: std::array::from_fn(|_| RwLock::new(HashSet::new())),
            dir_prefixes: std::array::from_fn(|_| RwLock::new(HashMap::new())),
            resolved_targets: std::array::from_fn(|_| RwLock::new(HashMap::new())),
            #[cfg(any(target_os = "macos", windows))]
            dir_entry_names: std::array::from_fn(|_| RwLock::new(HashMap::new())),
            max_cached_depth: AtomicUsize::new(0),
            max_prefix_depth: AtomicUsize::new(0),
            cached_bytes: AtomicUsize::new(0),
        }
    }

    pub(super) fn max_depth(&self) -> usize {
        self.max_cached_depth.load(Ordering::Acquire)
    }

    pub(super) fn max_prefix_depth(&self) -> usize {
        self.max_prefix_depth.load(Ordering::Acquire)
    }

    fn shard_index<K: Hash + ?Sized>(key: &K) -> usize {
        let mut hasher = DefaultHasher::new();
        key.hash(&mut hasher);
        usize::try_from(hasher.finish() & ((VERIFIED_DIR_CACHE_SHARDS - 1) as u64)).unwrap_or(0)
    }

    fn try_reserve_bytes(&self, bytes: usize) -> bool {
        let prev = self.cached_bytes.fetch_add(bytes, Ordering::Relaxed);
        if prev.saturating_add(bytes) <= MAX_RESOLVED_CACHE_BYTES {
            true
        } else {
            self.cached_bytes.fetch_sub(bytes, Ordering::Relaxed);
            false
        }
    }

    pub(super) fn contains(&self, path: &Path) -> bool {
        self.shards[Self::shard_index(path)]
            .read()
            .is_ok_and(|guard| guard.contains(path))
    }

    pub(super) fn insert(&self, path: PathBuf, depth: usize) {
        let shard = &self.shards[Self::shard_index(&path)];
        if shard.read().is_ok_and(|guard| guard.contains(&path)) {
            return;
        }
        if let Ok(mut guard) = shard.write()
            && guard.len() < MAX_VERIFIED_DIR_CACHE_ENTRIES_PER_SHARD
            && guard.insert(path)
        {
            self.max_cached_depth.fetch_max(depth, Ordering::Release);
        }
    }

    pub(super) fn get_dir_prefix(
        &self,
        canonical_root: &Path,
        logical_prefix: &Path,
    ) -> Option<Result<CachedPrefixState, CachedTargetErr>> {
        self.dir_prefixes[Self::shard_index(logical_prefix)]
            .read()
            .ok()?
            .get(&(canonical_root.to_path_buf(), logical_prefix.to_path_buf()))
            .cloned()
    }

    pub(super) fn insert_dir_prefix(
        &self,
        canonical_root: &Path,
        logical_prefix: PathBuf,
        depth: usize,
        state: Result<CachedPrefixState, CachedTargetErr>,
    ) {
        let shard = &self.dir_prefixes[Self::shard_index(&logical_prefix)];
        let key = (canonical_root.to_path_buf(), logical_prefix);
        if shard.read().is_ok_and(|guard| guard.contains_key(&key)) {
            return;
        }
        let approx = key
            .0
            .as_os_str()
            .len()
            .saturating_add(key.1.as_os_str().len())
            .saturating_add(match &state {
                Ok(s) => s
                    .cur
                    .as_os_str()
                    .len()
                    .saturating_add(s.symlink_hops.iter().map(String::len).sum::<usize>())
                    .saturating_add(64),
                Err((msg, hops)) => msg
                    .len()
                    .saturating_add(hops.iter().map(String::len).sum::<usize>())
                    .saturating_add(32),
            });
        if !self.try_reserve_bytes(approx) {
            return;
        }
        if let Ok(mut guard) = shard.write()
            && guard.len() < MAX_VERIFIED_DIR_CACHE_ENTRIES_PER_SHARD
            && !guard.contains_key(&key)
        {
            guard.insert(key, state);
            self.max_prefix_depth.fetch_max(depth, Ordering::Release);
        } else {
            self.cached_bytes.fetch_sub(approx, Ordering::Relaxed);
        }
    }

    pub(super) fn get_resolved_target(
        &self,
        root: &Path,
        norm_rel: &str,
    ) -> Option<Result<ResolvedTargetPaths, CachedTargetErr>> {
        let shard = &self.resolved_targets[Self::shard_index(norm_rel)];
        let guard = shard.read().ok()?;
        guard
            .get(&(root.to_path_buf(), norm_rel.to_owned()))
            .cloned()
    }

    pub(super) fn insert_resolved_target(
        &self,
        root: PathBuf,
        norm_rel: String,
        result: Result<ResolvedTargetPaths, CachedTargetErr>,
    ) {
        let approx = root
            .as_os_str()
            .len()
            .saturating_add(norm_rel.len())
            .saturating_add(match &result {
                Ok(resolved) => resolved
                    .physical
                    .as_ref()
                    .map_or(0, String::len)
                    .saturating_add(resolved.symlink_hops.iter().map(String::len).sum::<usize>()),
                Err((msg, hops)) => msg
                    .len()
                    .saturating_add(hops.iter().map(String::len).sum::<usize>()),
            })
            .saturating_add(64);
        if !self.try_reserve_bytes(approx) {
            return;
        }
        let shard = &self.resolved_targets[Self::shard_index(norm_rel.as_str())];
        let key = (root, norm_rel);
        if let Ok(mut guard) = shard.write()
            && guard.len() < MAX_VERIFIED_DIR_CACHE_ENTRIES_PER_SHARD
            && !guard.contains_key(&key)
        {
            guard.insert(key, result);
        } else {
            self.cached_bytes.fetch_sub(approx, Ordering::Relaxed);
        }
    }

    #[cfg(any(target_os = "macos", windows))]
    pub(super) fn get_or_load_dir_entry_names(&self, dir: &Path) -> Option<Arc<DirEntryNames>> {
        let shard = &self.dir_entry_names[Self::shard_index(dir)];
        if let Ok(guard) = shard.read()
            && let Some(hit) = guard.get(dir)
        {
            return Some(Arc::clone(hit));
        }
        let loaded = load_dir_entry_names(dir)?;
        let approx = dir
            .as_os_str()
            .len()
            .saturating_add(
                loaded
                    .exact
                    .iter()
                    .map(String::len)
                    .sum::<usize>()
                    .saturating_mul(3),
            )
            .saturating_add(64);
        let arc = Arc::new(loaded);
        if self.try_reserve_bytes(approx) {
            if let Ok(mut guard) = shard.write()
                && guard.len() < MAX_VERIFIED_DIR_CACHE_ENTRIES_PER_SHARD
                && !guard.contains_key(dir)
            {
                guard.insert(dir.to_path_buf(), Arc::clone(&arc));
            } else {
                self.cached_bytes.fetch_sub(approx, Ordering::Relaxed);
            }
        }
        Some(arc)
    }

    pub(crate) fn clear(&self) {
        for shard in &self.shards {
            if let Ok(mut guard) = shard.write() {
                guard.clear();
            }
        }
        for shard in &self.dir_prefixes {
            if let Ok(mut guard) = shard.write() {
                guard.clear();
            }
        }
        for shard in &self.resolved_targets {
            if let Ok(mut guard) = shard.write() {
                guard.clear();
            }
        }
        #[cfg(any(target_os = "macos", windows))]
        for shard in &self.dir_entry_names {
            if let Ok(mut guard) = shard.write() {
                guard.clear();
            }
        }
        self.max_cached_depth.store(0, Ordering::Release);
        self.max_prefix_depth.store(0, Ordering::Release);
        self.cached_bytes.store(0, Ordering::Release);
    }
}

#[cfg(any(target_os = "macos", windows))]
pub(super) fn load_dir_entry_names(dir: &Path) -> Option<DirEntryNames> {
    #[cfg(target_os = "macos")]
    use std::os::unix::fs::DirEntryExt;

    let entries = fs::read_dir(dir).ok()?;
    let mut names = DirEntryNames::default();
    for entry in entries.flatten() {
        let raw = entry.file_name();
        let Some(name_str) = raw.to_str() else {
            continue;
        };
        let nfc = normalize_platform_path(name_str).into_owned();
        #[cfg(target_os = "macos")]
        {
            names
                .by_ino
                .entry(entry.ino())
                .or_default()
                .push(nfc.clone());
        }
        #[cfg(windows)]
        {
            let folded = nfc.to_lowercase();
            names.folded.entry(folded).or_insert_with(|| nfc.clone());
        }
        names.exact.insert(nfc);
    }
    #[cfg(target_os = "macos")]
    for entries in names.by_ino.values_mut() {
        if entries.len() > 1 {
            entries.sort();
        }
    }
    Some(names)
}

fn is_submodule_gitfile(git_path: &Path) -> bool {
    let Ok(Some(raw)) = read_bounded_regular_string(git_path, 4096) else {
        return false;
    };
    let Some(gitdir) = raw
        .lines()
        .next()
        .and_then(|line| line.trim().strip_prefix("gitdir:"))
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return false;
    };
    // Linked git worktrees always contain a `commondir` file inside their gitdir; submodules do not.
    if let Some(base_dir) = git_path.parent() {
        let resolved = if Path::new(gitdir).is_absolute() {
            PathBuf::from(gitdir)
        } else {
            base_dir.join(gitdir)
        };
        if fs::symlink_metadata(resolved.join("commondir")).is_ok() {
            return false;
        }
    }
    let normalized = gitdir.replace('\\', "/");
    let Some(after_git) = normalized
        .rsplit_once("/.git/")
        .map(|(_, tail)| tail)
        .or_else(|| normalized.strip_prefix(".git/"))
    else {
        return false;
    };
    let mut last_kind: Option<&str> = None;
    let mut has_child_after_kind = false;
    for seg in after_git.split('/').filter(|s| !s.is_empty()) {
        if matches!(seg, "modules" | "worktrees") {
            last_kind = Some(seg);
            has_child_after_kind = false;
        } else if last_kind.is_some() {
            has_child_after_kind = true;
        }
    }
    last_kind == Some("modules") && has_child_after_kind
}

pub(crate) fn find_repo_root(start: &Path) -> PathBuf {
    let base = if start.is_file() {
        start.parent().unwrap_or(start)
    } else {
        start
    };
    let mut first_git_root: Option<PathBuf> = None;
    for ancestor in base.ancestors() {
        if fs::symlink_metadata(ancestor.join(CONFIG_FILE_NAME)).is_ok()
            || fs::symlink_metadata(ancestor.join(LOCKFILE_NAME)).is_ok()
        {
            return ancestor.to_path_buf();
        }
        let git_path = ancestor.join(".git");
        if let Ok(meta) = fs::symlink_metadata(&git_path) {
            if meta.file_type().is_file() && is_submodule_gitfile(&git_path) {
                if first_git_root.is_none() {
                    first_git_root = Some(ancestor.to_path_buf());
                }
                continue;
            }
            return first_git_root.unwrap_or_else(|| ancestor.to_path_buf());
        }
    }
    first_git_root.unwrap_or_else(|| base.to_path_buf())
}

pub(crate) fn load_config(repo_root: &Path) -> Result<Config, ClaimLockError> {
    let path = repo_root.join(CONFIG_FILE_NAME);
    let Some(raw) = read_bounded_regular_string(&path, MAX_METADATA_FILE_BYTES).map_err(|msg| {
        ClaimLockError::Config(format!("failed to read {}: {msg}", path.display()))
    })?
    else {
        return Ok(Config::default());
    };
    let cfg = parse_bounded_toml::<Config>(&raw, TomlPrescanLimits::CONFIG)
        .map_err(|err| ClaimLockError::Config(format!("invalid {}: {err}", path.display())))?;
    if cfg.scan.max_file_bytes == 0 || cfg.scan.max_file_bytes > MAX_ALLOWED_FILE_BYTES {
        return Err(ClaimLockError::Config(format!(
            "invalid {}: scan.max_file_bytes must be between 1 and {MAX_ALLOWED_FILE_BYTES} bytes",
            path.display()
        )));
    }
    let mut seen_env_vars: HashMap<String, String> = HashMap::new();
    for (alias, entry) in &cfg.repos {
        validate_repo_alias(alias).map_err(|msg| {
            ClaimLockError::Config(format!(
                "invalid {}: [repos] alias '{alias}': {msg}",
                path.display()
            ))
        })?;
        if entry.path().trim().is_empty() {
            return Err(ClaimLockError::Config(format!(
                "invalid {}: [repos] entry '{alias}' path must not be empty",
                path.display()
            )));
        }
        let env_var = alias_env_var_name(alias);
        if let Some(prev) = seen_env_vars.insert(env_var.clone(), alias.clone()) {
            return Err(ClaimLockError::Config(format!(
                "invalid {}: [repos] aliases '{prev}' and '{alias}' map to the same override env var '{env_var}'",
                path.display()
            )));
        }
    }
    Ok(cfg)
}

pub(crate) fn open_regular_nofollow(path: &Path) -> std::io::Result<File> {
    let mut opts = fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    opts.open(path)
}

#[cfg(unix)]
pub(crate) fn is_symlink_open_error(err: &std::io::Error) -> bool {
    err.raw_os_error() == Some(libc::ELOOP)
}

#[cfg(not(unix))]
pub(crate) fn is_symlink_open_error(_err: &std::io::Error) -> bool {
    false
}

/// Reads an optional regular (non-symlink) UTF-8 file up to `max_bytes`.
/// Returns `Ok(None)` when the path does not exist, and rejects symlinks, FIFOs,
/// directories, devices, and oversized files before blocking or over-allocating.
pub(crate) fn read_bounded_regular_string(
    path: &Path,
    max_bytes: usize,
) -> Result<Option<String>, String> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err.to_string()),
    };
    if meta.file_type().is_symlink() {
        return Err("refusing to read symlinked metadata file".to_owned());
    }
    if !meta.file_type().is_file() {
        return Err("path is not a regular file".to_owned());
    }
    if meta.len() > max_bytes as u64 {
        return Err(format!("file exceeds maximum size of {max_bytes} bytes"));
    }

    let file = match open_regular_nofollow(path) {
        Ok(f) => f,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) if is_symlink_open_error(&err) => {
            return Err("refusing to read symlinked metadata file".to_owned());
        }
        Err(err) => return Err(err.to_string()),
    };
    let opened_meta = file.metadata().map_err(|err| err.to_string())?;
    if !opened_meta.file_type().is_file() {
        return Err("opened path is not a regular file".to_owned());
    }
    let mut buf = Vec::with_capacity(
        usize::try_from(opened_meta.len())
            .unwrap_or(0)
            .min(max_bytes),
    );
    file.take((max_bytes as u64).saturating_add(1))
        .read_to_end(&mut buf)
        .map_err(|err| err.to_string())?;
    if buf.len() > max_bytes {
        return Err(format!("file exceeds maximum size of {max_bytes} bytes"));
    }
    String::from_utf8(buf)
        .map(Some)
        .map_err(|_| "file is not valid UTF-8".to_owned())
}
