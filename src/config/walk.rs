use std::collections::{BTreeSet, HashSet};
use std::io::Read;
use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use globset::{Glob, GlobSet, GlobSetBuilder};
use ignore::{ParallelVisitor, ParallelVisitorBuilder, WalkBuilder, WalkState};

use crate::errors::ClaimLockError;
use crate::lockfile::LOCKFILE_NAME;
use crate::models::Config;

use super::gitignore::SafeGitignoreCache;
use super::{is_git_segment, normalize_platform_path, path_to_posix};

const GIT_TIMEOUT_SECS: u64 = 30;
const MAX_GIT_OUTPUT_BYTES: usize = 32 * 1024 * 1024;
const GIT_POLL_BACKOFF_MS: &[u64] = &[1, 2, 5, 10];

const DEFAULT_EXCLUDE_DIRS: &[&str] = &[
    ".git",
    "node_modules",
    ".venv",
    "venv",
    "__pycache__",
    ".mypy_cache",
    ".pytest_cache",
    ".ruff_cache",
    ".superpowers",
];

const DEFAULT_ROOT_EXCLUDE_DIRS: &[&str] = &["dist", "build", "target"];

#[derive(Debug)]
struct ScopeTreeFilter {
    scope_set: HashSet<String>,
    ancestors: HashSet<String>,
}

impl ScopeTreeFilter {
    fn new(scope_paths: &[String]) -> Self {
        let mut scope_set = HashSet::with_capacity(scope_paths.len());
        let mut ancestors = HashSet::new();
        for raw in scope_paths {
            let trimmed = raw.trim_end_matches('/');
            if trimmed.is_empty() {
                continue;
            }
            scope_set.insert(trimmed.to_owned());
            let mut cur = trimmed;
            while let Some((parent, _)) = cur.rsplit_once('/') {
                if parent.is_empty() || !ancestors.insert(parent.to_owned()) {
                    break;
                }
                cur = parent;
            }
        }
        Self {
            scope_set,
            ancestors,
        }
    }

    fn matches_path(&self, rel_posix: &str) -> bool {
        if self.scope_set.contains(rel_posix) {
            return true;
        }
        let mut cur = rel_posix;
        while let Some((parent, _)) = cur.rsplit_once('/') {
            if self.scope_set.contains(parent) {
                return true;
            }
            cur = parent;
        }
        false
    }

    fn should_descend_dir(&self, rel_posix: &str) -> bool {
        self.ancestors.contains(rel_posix) || self.matches_path(rel_posix)
    }
}

fn is_git_metadata_path(rel_posix: &str) -> bool {
    rel_posix.split('/').any(is_git_segment)
}

fn normalize_git_path(raw: &str) -> String {
    #[cfg(windows)]
    {
        normalize_platform_path(&raw.replace('\\', "/")).into_owned()
    }
    #[cfg(not(windows))]
    {
        normalize_platform_path(raw).into_owned()
    }
}

fn accept_walk_entry(
    entry: &ignore::DirEntry,
    repo_root: &Path,
    include_set: &GlobSet,
    exclude_set: &GlobSet,
    scope_filter: Option<&ScopeTreeFilter>,
) -> Option<String> {
    if !entry.file_type().is_some_and(|ft| ft.is_file()) {
        return None;
    }
    let rel = entry.path().strip_prefix(repo_root).ok()?;
    let rel_posix = path_to_posix(rel)?;
    if rel_posix.is_empty()
        || rel_posix.eq_ignore_ascii_case(LOCKFILE_NAME)
        || is_git_metadata_path(&rel_posix)
    {
        return None;
    }
    if let Some(scope) = scope_filter
        && !scope.matches_path(&rel_posix)
    {
        return None;
    }
    if !include_set.is_match(&rel_posix) || exclude_set.is_match(&rel_posix) {
        return None;
    }
    Some(rel_posix)
}

fn record_parallel_walk_error(shared_error: &Mutex<Option<String>>, message: String) {
    if let Ok(mut guard) = shared_error.lock() {
        match guard.as_mut() {
            Some(existing) if message < *existing => *existing = message,
            Some(_) => {}
            None => *guard = Some(message),
        }
    }
}

struct ParallelFileCollectorBuilder {
    repo_root: Arc<Path>,
    include_set: Arc<GlobSet>,
    exclude_set: Arc<GlobSet>,
    scope_filter: Option<Arc<ScopeTreeFilter>>,
    shared_files: Arc<Mutex<Vec<String>>>,
    shared_error: Arc<Mutex<Option<String>>>,
    has_error: Arc<AtomicBool>,
}

struct ParallelFileCollector {
    repo_root: Arc<Path>,
    include_set: Arc<GlobSet>,
    exclude_set: Arc<GlobSet>,
    scope_filter: Option<Arc<ScopeTreeFilter>>,
    local_files: Vec<String>,
    shared_files: Arc<Mutex<Vec<String>>>,
    shared_error: Arc<Mutex<Option<String>>>,
    has_error: Arc<AtomicBool>,
}

impl<'s> ParallelVisitorBuilder<'s> for ParallelFileCollectorBuilder {
    fn build(&mut self) -> Box<dyn ParallelVisitor + 's> {
        Box::new(ParallelFileCollector {
            repo_root: Arc::clone(&self.repo_root),
            include_set: Arc::clone(&self.include_set),
            exclude_set: Arc::clone(&self.exclude_set),
            scope_filter: self.scope_filter.as_ref().map(Arc::clone),
            local_files: Vec::new(),
            shared_files: Arc::clone(&self.shared_files),
            shared_error: Arc::clone(&self.shared_error),
            has_error: Arc::clone(&self.has_error),
        })
    }
}

impl ParallelVisitor for ParallelFileCollector {
    fn visit(&mut self, entry: Result<ignore::DirEntry, ignore::Error>) -> WalkState {
        let entry = match entry {
            Ok(e) => e,
            Err(err) => {
                self.has_error.store(true, Ordering::Relaxed);
                record_parallel_walk_error(
                    &self.shared_error,
                    format!(
                        "failed to walk repository {}: {err}",
                        self.repo_root.display()
                    ),
                );
                return WalkState::Continue;
            }
        };
        if self.has_error.load(Ordering::Relaxed) {
            return WalkState::Continue;
        }
        if let Some(rel_posix) = accept_walk_entry(
            &entry,
            self.repo_root.as_ref(),
            &self.include_set,
            &self.exclude_set,
            self.scope_filter.as_deref(),
        ) {
            self.local_files.push(rel_posix);
        }
        WalkState::Continue
    }
}

impl Drop for ParallelFileCollector {
    fn drop(&mut self) {
        if !self.local_files.is_empty()
            && let Ok(mut guard) = self.shared_files.lock()
        {
            guard.append(&mut self.local_files);
        }
    }
}

pub(crate) fn list_repo_files_scoped(
    repo_root: &Path,
    config: &Config,
    scope_paths: Option<&[String]>,
) -> Result<Vec<String>, ClaimLockError> {
    if let Some(scopes) = scope_paths
        && scopes.is_empty()
    {
        return Ok(Vec::new());
    }

    let walk_root = std::fs::canonicalize(repo_root).unwrap_or_else(|_| repo_root.to_path_buf());
    let include_set = Arc::new(build_globset(&config.scan.include)?);
    let exclude_set = Arc::new(build_globset(&config.scan.exclude)?);
    let dir_prune_set = build_dir_prune_globset(&config.scan.exclude)?;
    let scope_filter = scope_paths.map(|paths| Arc::new(ScopeTreeFilter::new(paths)));
    let gitignore = config
        .scan
        .respect_gitignore
        .then(|| Arc::new(SafeGitignoreCache::new(&walk_root)));
    let repo_root_arc: Arc<Path> = Arc::from(walk_root.as_path());
    let filter_root = Arc::clone(&repo_root_arc);
    let filter_scope = scope_filter.as_ref().map(Arc::clone);

    let mut builder = WalkBuilder::new(&walk_root);
    builder
        .hidden(false)
        .ignore(false)
        .git_ignore(false)
        .git_global(false)
        .git_exclude(false)
        .parents(false)
        .require_git(false)
        .follow_links(false)
        .filter_entry(move |e| {
            filter_walk_entry(
                e,
                filter_root.as_ref(),
                dir_prune_set.as_ref(),
                filter_scope.as_deref(),
                gitignore.as_deref(),
            )
        });

    let mut files = if scope_paths.is_some_and(|s| s.len() <= 32) {
        collect_walk_sequential(
            &builder,
            &walk_root,
            &include_set,
            &exclude_set,
            scope_filter.as_deref(),
        )?
    } else {
        collect_walk_parallel(
            &builder,
            repo_root_arc,
            include_set,
            exclude_set,
            scope_filter,
        )?
    };

    files.sort();
    Ok(files)
}

fn filter_walk_entry(
    entry: &ignore::DirEntry,
    repo_root: &Path,
    dir_prune_set: Option<&GlobSet>,
    scope_filter: Option<&ScopeTreeFilter>,
    gitignore: Option<&SafeGitignoreCache>,
) -> bool {
    if entry.depth() == 0 {
        return true;
    }
    let Some(name) = entry.file_name().to_str() else {
        return false;
    };
    // Always skip `.git` regardless of entry type (regular file in worktrees/submodules,
    // directory in standard clones, or symlink).
    if is_git_segment(name) {
        return false;
    }
    if entry.depth() == 1 && name.eq_ignore_ascii_case(LOCKFILE_NAME) {
        return false;
    }
    let is_dir = entry.file_type().is_some_and(|ft| ft.is_dir());
    if is_dir {
        if DEFAULT_EXCLUDE_DIRS.contains(&name) {
            return false;
        }
        if entry.depth() == 1 && DEFAULT_ROOT_EXCLUDE_DIRS.contains(&name) {
            return false;
        }
    }
    if let Some(gi) = gitignore
        && gi.is_ignored(entry.path(), is_dir)
    {
        return false;
    }
    let need_rel = (is_dir && dir_prune_set.is_some()) || scope_filter.is_some();
    if need_rel
        && let Ok(rel) = entry.path().strip_prefix(repo_root)
        && let Some(rel_posix) = path_to_posix(rel)
    {
        if is_dir
            && let Some(prune) = dir_prune_set
            && prune.is_match(&rel_posix)
        {
            return false;
        }
        if let Some(scope) = scope_filter {
            return if is_dir {
                scope.should_descend_dir(&rel_posix)
            } else {
                scope.matches_path(&rel_posix)
            };
        }
    }
    true
}

fn collect_walk_sequential(
    builder: &WalkBuilder,
    repo_root: &Path,
    include_set: &GlobSet,
    exclude_set: &GlobSet,
    scope_filter: Option<&ScopeTreeFilter>,
) -> Result<Vec<String>, ClaimLockError> {
    let mut out = Vec::new();
    for entry in builder.build() {
        let entry = entry.map_err(|err| {
            ClaimLockError::Io(std::io::Error::other(format!(
                "failed to walk repository {}: {err}",
                repo_root.display()
            )))
        })?;
        if let Some(rel_posix) =
            accept_walk_entry(&entry, repo_root, include_set, exclude_set, scope_filter)
        {
            out.push(rel_posix);
        }
    }
    Ok(out)
}

fn collect_walk_parallel(
    builder: &WalkBuilder,
    repo_root_arc: Arc<Path>,
    include_set: Arc<GlobSet>,
    exclude_set: Arc<GlobSet>,
    scope_filter: Option<Arc<ScopeTreeFilter>>,
) -> Result<Vec<String>, ClaimLockError> {
    let shared_files = Arc::new(Mutex::new(Vec::new()));
    let shared_error = Arc::new(Mutex::new(None));
    let has_error = Arc::new(AtomicBool::new(false));
    let mut collector = ParallelFileCollectorBuilder {
        repo_root: repo_root_arc,
        include_set,
        exclude_set,
        scope_filter,
        shared_files: Arc::clone(&shared_files),
        shared_error: Arc::clone(&shared_error),
        has_error,
    };
    builder.build_parallel().visit(&mut collector);
    if let Ok(mut err_guard) = shared_error.lock()
        && let Some(msg) = err_guard.take()
    {
        return Err(ClaimLockError::Io(std::io::Error::other(msg)));
    }
    Ok(shared_files
        .lock()
        .map(|mut guard| std::mem::take(&mut *guard))
        .unwrap_or_default())
}

pub(crate) fn list_git_changed_files(
    repo_root: &Path,
    base_ref: Option<&str>,
) -> Result<BTreeSet<String>, ClaimLockError> {
    if let Some(base) = base_ref {
        let trimmed = base.trim();
        if trimmed.is_empty() || trimmed.starts_with('-') {
            return Err(ClaimLockError::Usage(format!(
                "invalid git base ref '{base}' (must not be empty or start with '-')"
            )));
        }
        let prefix = git_show_prefix(repo_root)?;
        let range = format!("{trimmed}...HEAD");
        // `--no-relative` prevents user-level `diff.relative = true` from double-stripping `prefix`.
        let output = run_git_with_timeout(
            repo_root,
            &[
                "diff",
                "--no-relative",
                "--no-ext-diff",
                "--no-textconv",
                "--ignore-submodules=none",
                "--name-status",
                "-z",
                &range,
                "--",
            ],
            Duration::from_secs(GIT_TIMEOUT_SECS),
        )?;
        if !output.status.success() {
            return Err(ClaimLockError::Git(format!(
                "git diff {range} failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        return Ok(strip_git_prefix(
            parse_git_name_status_z(&output.stdout),
            &prefix,
        ));
    }

    let prefix = git_show_prefix(repo_root)?;
    let output = run_git_with_timeout(
        repo_root,
        &[
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--ignore-submodules=none",
        ],
        Duration::from_secs(GIT_TIMEOUT_SECS),
    )?;
    if !output.status.success() {
        return Err(ClaimLockError::Git(format!(
            "git status failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(strip_git_prefix(
        parse_git_porcelain_z(&output.stdout),
        &prefix,
    ))
}

fn git_show_prefix(repo_root: &Path) -> Result<String, ClaimLockError> {
    let output = run_git_with_timeout(
        repo_root,
        &["rev-parse", "--show-prefix"],
        Duration::from_secs(GIT_TIMEOUT_SECS),
    )?;
    if !output.status.success() {
        return Err(ClaimLockError::Git(format!(
            "git rev-parse --show-prefix failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    let raw = String::from_utf8_lossy(&output.stdout);
    Ok(normalize_git_path(raw.trim_end_matches(['\r', '\n'])))
}

fn run_git_with_timeout(
    repo_root: &Path,
    args: &[&str],
    timeout: Duration,
) -> Result<Output, ClaimLockError> {
    let child = Command::new("git")
        .current_dir(repo_root)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args(["-c", "core.fsmonitor=false"])
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| ClaimLockError::Git(format!("failed to invoke git: {err}")))?;

    let subcmd = args.first().copied().unwrap_or("");
    wait_child_with_timeout(child, subcmd, timeout)
}

fn wait_child_with_timeout(
    mut child: Child,
    subcmd: &str,
    timeout: Duration,
) -> Result<Output, ClaimLockError> {
    let deadline = Instant::now() + timeout;
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();

    let (stdout_tx, stdout_rx) = mpsc::channel();
    let (stderr_tx, stderr_rx) = mpsc::channel();
    thread::spawn(move || {
        if stdout_tx.send(read_pipe_bounded(stdout_pipe)).is_err() {
            // Receiver dropped after timeout.
        }
    });
    thread::spawn(move || {
        if stderr_tx.send(read_pipe_bounded(stderr_pipe)).is_err() {
            // Receiver dropped after timeout.
        }
    });

    let mut poll_step = 0usize;
    let status = loop {
        let now = Instant::now();
        if now >= deadline {
            kill_and_reap(&mut child);
            return Err(ClaimLockError::Git(format!(
                "git {subcmd} timed out after {}s",
                timeout.as_secs()
            )));
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                let backoff_ms = GIT_POLL_BACKOFF_MS.get(poll_step).copied().unwrap_or(10);
                poll_step = poll_step.saturating_add(1);
                let sleep_dur =
                    Duration::from_millis(backoff_ms).min(deadline.saturating_duration_since(now));
                thread::sleep(sleep_dur);
            }
            Err(err) => {
                kill_and_reap(&mut child);
                return Err(ClaimLockError::Git(format!(
                    "failed waiting for git process: {err}"
                )));
            }
        }
    };

    let stdout = recv_pipe_before_deadline(&stdout_rx, deadline, subcmd, timeout)?;
    let stderr = recv_pipe_before_deadline(&stderr_rx, deadline, subcmd, timeout)?;
    if stdout.len() > MAX_GIT_OUTPUT_BYTES || stderr.len() > MAX_GIT_OUTPUT_BYTES {
        return Err(ClaimLockError::Git(format!(
            "git {subcmd} output exceeded maximum size of {MAX_GIT_OUTPUT_BYTES} bytes"
        )));
    }
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

fn recv_pipe_before_deadline(
    rx: &mpsc::Receiver<Vec<u8>>,
    deadline: Instant,
    subcmd: &str,
    timeout: Duration,
) -> Result<Vec<u8>, ClaimLockError> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    match rx.recv_timeout(remaining) {
        Ok(bytes) => Ok(bytes),
        Err(mpsc::RecvTimeoutError::Disconnected) => Ok(Vec::new()),
        Err(mpsc::RecvTimeoutError::Timeout) => Err(ClaimLockError::Git(format!(
            "git {subcmd} timed out after {}s waiting for output pipes to close",
            timeout.as_secs()
        ))),
    }
}

fn read_pipe_bounded<R: Read>(pipe: Option<R>) -> Vec<u8> {
    let mut buf = Vec::new();
    if let Some(pipe) = pipe {
        drop(
            pipe.take((MAX_GIT_OUTPUT_BYTES as u64).saturating_add(1))
                .read_to_end(&mut buf),
        );
    }
    buf
}

fn kill_and_reap(child: &mut Child) {
    drop(child.kill());
    drop(child.wait());
}

fn strip_git_prefix(paths: BTreeSet<String>, prefix: &str) -> BTreeSet<String> {
    if prefix.is_empty() {
        return paths;
    }
    paths
        .into_iter()
        .filter_map(|p| p.strip_prefix(prefix).map(str::to_owned))
        .filter(|p| !p.is_empty())
        .collect()
}

fn build_globset(patterns: &[String]) -> Result<GlobSet, ClaimLockError> {
    let mut builder = GlobSetBuilder::new();
    for pat in patterns {
        let glob = Glob::new(pat)
            .map_err(|err| ClaimLockError::Config(format!("invalid glob '{pat}': {err}")))?;
        builder.add(glob);
    }
    builder
        .build()
        .map_err(|err| ClaimLockError::Config(format!("failed to compile globs: {err}")))
}

fn build_dir_prune_globset(patterns: &[String]) -> Result<Option<GlobSet>, ClaimLockError> {
    let mut builder = GlobSetBuilder::new();
    let mut added = false;
    for pat in patterns {
        // `exclude_set` already validated every pattern; skip patterns whose stripped prefix is
        // not independently compilable (e.g. Unix `foo\/**` -> dangling `foo\`).
        if let Some(dir_pat) = pat.strip_suffix("/**")
            && !dir_pat.is_empty()
            && !dir_pat.ends_with('/')
            && let Ok(glob) = Glob::new(dir_pat)
        {
            builder.add(glob);
            added = true;
        }
    }
    if !added {
        return Ok(None);
    }
    builder
        .build()
        .map(Some)
        .map_err(|err| ClaimLockError::Config(format!("failed to compile globs: {err}")))
}

fn parse_git_porcelain_z(stdout: &[u8]) -> BTreeSet<String> {
    let mut changed = BTreeSet::new();
    let mut parts = stdout.split(|&b| b == 0).peekable();
    while let Some(entry) = parts.next() {
        if entry.len() < 4 {
            continue;
        }
        let status_x = entry[0];
        let status_y = entry[1];
        let path_bytes = &entry[3..];
        if let Ok(path) = std::str::from_utf8(path_bytes) {
            changed.insert(normalize_git_path(path));
        }
        // Renames/copies emit an extra NUL-terminated original path right after the new path.
        if (matches!(status_x, b'R' | b'C') || matches!(status_y, b'R' | b'C'))
            && let Some(orig_bytes) = parts.next()
            && let Ok(orig) = std::str::from_utf8(orig_bytes)
            && !orig.is_empty()
        {
            changed.insert(normalize_git_path(orig));
        }
    }
    changed
}

fn parse_git_name_status_z(stdout: &[u8]) -> BTreeSet<String> {
    let mut changed = BTreeSet::new();
    let mut parts = stdout.split(|&b| b == 0);
    while let Some(status_bytes) = parts.next() {
        if status_bytes.is_empty() {
            continue;
        }
        let first = status_bytes[0];
        if let Some(path1) = parts.next()
            && let Ok(p) = std::str::from_utf8(path1)
            && !p.is_empty()
        {
            changed.insert(normalize_git_path(p));
        }
        if matches!(first, b'R' | b'C')
            && let Some(path2) = parts.next()
            && let Ok(p) = std::str::from_utf8(path2)
            && !p.is_empty()
        {
            changed.insert(normalize_git_path(p));
        }
    }
    changed
}

#[cfg(test)]
#[path = "../../tests/unit/config/walk.rs"]
mod tests;
