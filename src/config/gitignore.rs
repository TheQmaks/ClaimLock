use std::collections::HashMap;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};

use ignore::Match;
use ignore::gitignore::{Gitignore, GitignoreBuilder};

use super::global_gitignore::{GlobalGitignoreEnv, build_global_gitignore_with_env};
use super::{MAX_METADATA_FILE_BYTES, read_bounded_regular_string};

const MAX_GITIGNORE_TOTAL_BYTES: usize = 16 * 1024 * 1024;
const MAX_GITIGNORE_DIR_CACHE_ENTRIES: usize = 50_000;
const MAX_GITFILE_BYTES: usize = 4_096;

#[derive(Debug)]
struct DirGitignore {
    parent: Option<Arc<Self>>,
    matcher: Option<Gitignore>,
}

/// Safe, bounded, no-symlink `.gitignore` and `.git/info/exclude` evaluator for repository walks.
/// Replaces `ignore::WalkBuilder`'s implicit `File::open` calls so symlinked, FIFO, device, or
/// oversized `.gitignore` files cannot hang, OOM, or escape the repository.
#[derive(Debug)]
pub(super) struct SafeGitignoreCache {
    walk_root: PathBuf,
    root_node: Arc<DirGitignore>,
    dirs: RwLock<HashMap<PathBuf, Arc<DirGitignore>>>,
    total_bytes: AtomicUsize,
}

impl SafeGitignoreCache {
    pub(super) fn new(walk_root: &Path) -> Self {
        Self::new_with_env(walk_root, &GlobalGitignoreEnv::from_process_env())
    }

    pub(super) fn new_with_env(walk_root: &Path, env: &GlobalGitignoreEnv) -> Self {
        let total_bytes = AtomicUsize::new(0);
        let git_root = find_enclosing_git_root(walk_root);
        let global_base = git_root.as_deref().unwrap_or(walk_root);
        let global_matcher = build_global_gitignore_with_env(global_base, env, &total_bytes);
        let mut chain = Arc::new(DirGitignore {
            parent: None,
            matcher: global_matcher,
        });

        if let Some(git_root) = git_root {
            if let Some(exclude_matcher) = load_git_info_exclude(&git_root, &total_bytes) {
                chain = Arc::new(DirGitignore {
                    parent: Some(chain),
                    matcher: Some(exclude_matcher),
                });
            }
            let mut ancestors = Vec::new();
            for anc in walk_root.ancestors() {
                ancestors.push(anc);
                if anc == git_root {
                    break;
                }
            }
            for anc in ancestors.into_iter().rev() {
                let matcher = load_dir_gitignore(anc, &total_bytes);
                if matcher.is_some() || anc == walk_root {
                    chain = Arc::new(DirGitignore {
                        parent: Some(chain),
                        matcher,
                    });
                }
            }
        } else {
            let matcher = load_dir_gitignore(walk_root, &total_bytes);
            chain = Arc::new(DirGitignore {
                parent: Some(chain),
                matcher,
            });
        }

        let mut dirs = HashMap::new();
        dirs.insert(walk_root.to_path_buf(), Arc::clone(&chain));
        Self {
            walk_root: walk_root.to_path_buf(),
            root_node: chain,
            dirs: RwLock::new(dirs),
            total_bytes,
        }
    }

    pub(super) fn is_ignored(&self, path: &Path, is_dir: bool) -> bool {
        let parent_dir = path.parent().unwrap_or(&self.walk_root);
        let node = self.matcher_for_dir(parent_dir);
        let mut cur = Some(node.as_ref());
        while let Some(layer) = cur {
            if let Some(ref matcher) = layer.matcher {
                match matcher.matched(path, is_dir) {
                    Match::Ignore(_) => return true,
                    Match::Whitelist(_) => return false,
                    Match::None => {}
                }
            }
            cur = layer.parent.as_deref();
        }
        false
    }

    fn matcher_for_dir(&self, dir: &Path) -> Arc<DirGitignore> {
        if dir == self.walk_root || !dir.starts_with(&self.walk_root) {
            return Arc::clone(&self.root_node);
        }
        if let Ok(guard) = self.dirs.read()
            && let Some(hit) = guard.get(dir)
        {
            return Arc::clone(hit);
        }

        // Collect uncached ancestors from `dir` up to `walk_root`, then build top-down without
        // holding the RwLock across filesystem I/O.
        let mut missing = Vec::new();
        let mut probe = dir;
        let base = loop {
            if probe == self.walk_root || !probe.starts_with(&self.walk_root) {
                break Arc::clone(&self.root_node);
            }
            if let Ok(guard) = self.dirs.read()
                && let Some(hit) = guard.get(probe)
            {
                break Arc::clone(hit);
            }
            missing.push(probe.to_path_buf());
            match probe.parent() {
                Some(p) => probe = p,
                None => break Arc::clone(&self.root_node),
            }
        };

        let mut cur = base;
        for anc in missing.into_iter().rev() {
            let matcher = load_dir_gitignore(&anc, &self.total_bytes);
            let next = Arc::new(DirGitignore {
                parent: Some(cur),
                matcher,
            });
            if let Ok(mut guard) = self.dirs.write()
                && guard.len() < MAX_GITIGNORE_DIR_CACHE_ENTRIES
            {
                cur = Arc::clone(guard.entry(anc).or_insert_with(|| Arc::clone(&next)));
            } else {
                cur = next;
            }
        }
        cur
    }
}

fn find_enclosing_git_root(walk_root: &Path) -> Option<PathBuf> {
    for anc in walk_root.ancestors() {
        let dot_git = anc.join(".git");
        if let Ok(meta) = fs::symlink_metadata(&dot_git)
            && !meta.file_type().is_symlink()
            && (meta.file_type().is_dir() || meta.file_type().is_file())
        {
            return Some(anc.to_path_buf());
        }
    }
    None
}

fn load_git_info_exclude(git_root: &Path, total_bytes: &AtomicUsize) -> Option<Gitignore> {
    let common_git_dir = resolve_validated_common_git_dir(git_root)?;
    let info_dir = common_git_dir.join("info");
    if !is_real_dir_no_symlink(&info_dir) {
        return None;
    }
    let exclude_path = info_dir.join("exclude");
    load_gitignore_from_path(git_root, &exclude_path, total_bytes)
}

fn is_real_dir_no_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .is_ok_and(|meta| !meta.file_type().is_symlink() && meta.file_type().is_dir())
}

fn is_real_file_no_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .is_ok_and(|meta| !meta.file_type().is_symlink() && meta.file_type().is_file())
}

pub(super) fn resolve_relative_no_symlink(base: &Path, rel: &Path) -> Option<PathBuf> {
    let mut cur = base.to_path_buf();
    for comp in rel.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !cur.pop() {
                    return None;
                }
            }
            Component::Normal(seg) => {
                cur.push(seg);
                if !is_real_dir_no_symlink(&cur) {
                    return None;
                }
            }
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    is_real_dir_no_symlink(&cur).then_some(cur)
}

fn resolve_dir_no_symlink(base: &Path, target: &Path, git_root: &Path) -> Option<PathBuf> {
    if target.is_absolute() {
        resolve_absolute_git_dir_no_symlink(target, git_root)
    } else {
        let rel = if target.as_os_str().is_empty() {
            Path::new(".")
        } else {
            target
        };
        resolve_relative_no_symlink(base, rel)
    }
}

fn resolve_worktree_common_git_dir(
    git_root: &Path,
    canon_root: &Path,
    canon_git_dir: &Path,
    commondir_raw: &str,
) -> Option<PathBuf> {
    let backlink_raw =
        read_bounded_regular_string(&canon_git_dir.join("gitdir"), MAX_GITFILE_BYTES)
            .ok()
            .flatten()?;
    let backlink = Path::new(backlink_raw.trim());
    if backlink.file_name() != Some(std::ffi::OsStr::new(".git")) {
        return None;
    }
    let backlink_parent = backlink.parent()?;
    let resolved_backlink_parent =
        resolve_dir_no_symlink(canon_git_dir, backlink_parent, git_root)?;
    let canon_backlink_parent = fs::canonicalize(&resolved_backlink_parent).ok()?;
    if canon_backlink_parent != canon_root {
        return None;
    }

    let common_target = Path::new(commondir_raw.trim());
    if common_target.as_os_str().is_empty() {
        return None;
    }
    let common_dir = resolve_dir_no_symlink(canon_git_dir, common_target, git_root)?;
    let canon_common_dir = fs::canonicalize(&common_dir).ok()?;
    let worktrees_dir = canon_common_dir.join("worktrees");
    if !is_real_dir_no_symlink(&worktrees_dir)
        || canon_git_dir.parent() != Some(worktrees_dir.as_path())
    {
        return None;
    }
    if !canon_common_dir.starts_with(canon_root) && canon_git_dir.starts_with(canon_root) {
        return None;
    }
    (is_real_file_no_symlink(&canon_common_dir.join("HEAD"))
        && is_real_dir_no_symlink(&canon_common_dir.join("objects")))
    .then_some(canon_common_dir)
}

fn resolve_validated_common_git_dir(git_root: &Path) -> Option<PathBuf> {
    let dot_git = git_root.join(".git");
    let meta = fs::symlink_metadata(&dot_git).ok()?;
    if meta.file_type().is_symlink() {
        return None;
    }
    if meta.file_type().is_dir() {
        return Some(dot_git);
    }
    if !meta.file_type().is_file() {
        return None;
    }
    let content = read_bounded_regular_string(&dot_git, MAX_GITFILE_BYTES)
        .ok()
        .flatten()?;
    let target = content.trim().strip_prefix("gitdir:")?.trim();
    if target.is_empty() {
        return None;
    }
    let canon_root = fs::canonicalize(git_root).ok()?;
    let git_dir = resolve_dir_no_symlink(&canon_root, Path::new(target), git_root)?;
    let canon_git_dir = fs::canonicalize(&git_dir).ok()?;
    if !is_real_dir_no_symlink(&canon_git_dir)
        || !is_real_file_no_symlink(&canon_git_dir.join("HEAD"))
    {
        return None;
    }

    // Linked git worktree: require bidirectional `gitdir` backlink to this checkout's `.git`
    // file, verify `<common_dir>/worktrees/<name>` structure, and reject out-of-repo `commondir`
    // when `git_dir` itself resides inside `canon_root`.
    if let Some(commondir_raw) =
        read_bounded_regular_string(&canon_git_dir.join("commondir"), MAX_GITFILE_BYTES)
            .ok()
            .flatten()
    {
        return resolve_worktree_common_git_dir(
            git_root,
            &canon_root,
            &canon_git_dir,
            &commondir_raw,
        );
    }

    // Submodule or in-repo gitdir: require real `objects` dir and either containment inside
    // canonicalized `git_root` or a genuine superproject `.git/modules/...` directory.
    if !is_real_dir_no_symlink(&canon_git_dir.join("objects")) {
        return None;
    }
    let is_in_repo = canon_git_dir.starts_with(&canon_root);
    let is_git_modules = canon_git_dir.ancestors().any(|anc| {
        anc.file_name() == Some(std::ffi::OsStr::new("modules"))
            && anc.parent().is_some_and(|dot_git| {
                dot_git.file_name() == Some(std::ffi::OsStr::new(".git"))
                    && is_real_dir_no_symlink(dot_git)
                    && dot_git
                        .parent()
                        .is_some_and(|sup| canon_root.starts_with(sup))
            })
    });
    (is_in_repo || is_git_modules).then_some(canon_git_dir)
}

fn resolve_absolute_git_dir_no_symlink(target: &Path, git_root: &Path) -> Option<PathBuf> {
    if target
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return None;
    }
    if !is_real_dir_no_symlink(target) {
        return None;
    }
    let canon_root = fs::canonicalize(git_root).ok()?;
    let mut cur = PathBuf::new();
    let mut canon_parent: Option<PathBuf> = None;
    for comp in target.components() {
        match comp {
            Component::Prefix(_) => cur.push(comp.as_os_str()),
            Component::RootDir => {
                cur.push(comp.as_os_str());
                canon_parent = Some(fs::canonicalize(&cur).ok()?);
            }
            Component::CurDir => {}
            Component::ParentDir => return None,
            Component::Normal(seg) => {
                let parent_canon = canon_parent.as_ref()?;
                cur.push(seg);
                if is_real_dir_no_symlink(&cur) {
                    canon_parent = Some(fs::canonicalize(&cur).ok()?);
                    continue;
                }
                if seg == std::ffi::OsStr::new(".git") {
                    return None;
                }
                if !fs::symlink_metadata(&cur).is_ok_and(|meta| meta.file_type().is_symlink()) {
                    return None;
                }
                // Allow OS-level symlink ancestors only when `canon_parent` is a strict ancestor
                // of `canon_root` and `canon(cur)` advances strictly deeper inside that ancestor
                // chain (e.g. `/tmp -> /private/tmp`), rejecting in-repo symlinks like `wt1/esc -> ..`.
                if !(canon_root.starts_with(parent_canon) && parent_canon != &canon_root) {
                    return None;
                }
                let c = fs::canonicalize(&cur).ok()?;
                if !(c.starts_with(parent_canon)
                    && c != *parent_canon
                    && canon_root.starts_with(&c)
                    && c != canon_root)
                {
                    return None;
                }
                canon_parent = Some(c);
            }
        }
    }
    fs::canonicalize(target).ok()
}

fn load_dir_gitignore(dir: &Path, total_bytes: &AtomicUsize) -> Option<Gitignore> {
    load_gitignore_from_path(dir, &dir.join(".gitignore"), total_bytes)
}

pub(super) fn load_gitignore_from_path(
    root: &Path,
    file_path: &Path,
    total_bytes: &AtomicUsize,
) -> Option<Gitignore> {
    let used = total_bytes.load(Ordering::Relaxed);
    if used >= MAX_GITIGNORE_TOTAL_BYTES {
        return None;
    }
    let remaining = (MAX_GITIGNORE_TOTAL_BYTES - used).min(MAX_METADATA_FILE_BYTES);
    let content = read_bounded_regular_string(file_path, remaining)
        .ok()
        .flatten()?;
    total_bytes.fetch_add(content.len(), Ordering::Relaxed);
    parse_gitignore_lines(root, &content)
}

fn parse_gitignore_lines(root: &Path, content: &str) -> Option<Gitignore> {
    let content = content.strip_prefix('\u{FEFF}').unwrap_or(content);
    let mut builder = GitignoreBuilder::new(root);
    let mut added = false;
    for line in content.lines() {
        if builder.add_line(None, line).is_ok() {
            added = true;
        }
    }
    if !added {
        return None;
    }
    builder.build().ok().filter(|gi| !gi.is_empty())
}

#[cfg(test)]
#[path = "../../tests/unit/config/gitignore.rs"]
mod tests;
