use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::time::Duration;

use tempfile::TempDir;

use super::*;
use crate::test_support::{init_git_repo, run_git};

fn list_repo_files(repo_root: &Path, config: &Config) -> Result<Vec<String>, ClaimLockError> {
    list_repo_files_scoped(repo_root, config, None)
}

#[test]
fn test_list_repo_files_respects_gitignore_untracked_and_excludes() {
    // Arrange
    let dir = TempDir::new().unwrap();
    init_git_repo(dir.path());
    fs::write(dir.path().join(".gitignore"), "ignored.txt\n").unwrap();
    fs::write(dir.path().join("tracked.md"), "hello\n").unwrap();
    fs::write(dir.path().join("ignored.txt"), "skip\n").unwrap();
    fs::write(dir.path().join("claimlock.lock"), "version = 1\n").unwrap();
    fs::create_dir_all(dir.path().join("fixtures")).unwrap();
    fs::write(dir.path().join("fixtures/sample.md"), "fixture\n").unwrap();
    run_git(dir.path(), &["add", ".gitignore", "tracked.md"]);
    run_git(dir.path(), &["commit", "-m", "init"]);
    fs::write(dir.path().join("untracked.md"), "new doc\n").unwrap();

    let mut cfg = Config::default();
    cfg.scan.exclude = vec!["fixtures/**".into()];
    let expected = vec![
        ".gitignore".to_owned(),
        "tracked.md".to_owned(),
        "untracked.md".to_owned(),
    ];

    // Act
    let files = list_repo_files(dir.path(), &cfg).unwrap();

    // Assert
    assert_eq!(files, expected);
}

#[test]
fn test_list_repo_files_works_outside_git_repo() {
    // Arrange
    let dir = TempDir::new().unwrap();
    fs::create_dir_all(dir.path().join("docs")).unwrap();
    fs::write(dir.path().join("docs/a.md"), "doc\n").unwrap();
    fs::create_dir_all(dir.path().join("target")).unwrap();
    fs::write(dir.path().join("target/out.bin"), "bin\n").unwrap();
    let expected = vec!["docs/a.md".to_owned()];

    // Act
    let files = list_repo_files(dir.path(), &Config::default()).unwrap();

    // Assert
    assert_eq!(files, expected);
}

#[test]
fn test_list_git_changed_files_covers_untracked_modified_deleted_and_base_ref() {
    // Arrange
    let dir = TempDir::new().unwrap();
    init_git_repo(dir.path());
    fs::write(dir.path().join("a.py"), "x = 1\n").unwrap();
    fs::write(dir.path().join("b.py"), "y = 2\n").unwrap();
    run_git(dir.path(), &["add", "a.py", "b.py"]);
    run_git(dir.path(), &["commit", "-m", "c1"]);

    // Modify a.py, delete b.py, add untracked c.md
    fs::write(dir.path().join("a.py"), "x = 2\n").unwrap();
    fs::remove_file(dir.path().join("b.py")).unwrap();
    fs::write(dir.path().join("c.md"), "new\n").unwrap();
    let expected_wt = BTreeSet::from(["a.py".to_owned(), "b.py".to_owned(), "c.md".to_owned()]);

    // Act (worktree + index)
    let wt_changed = list_git_changed_files(dir.path(), None).unwrap();

    // Assert
    assert_eq!(wt_changed, expected_wt);

    // Arrange commit c2, clean worktree, compare against HEAD~1
    run_git(dir.path(), &["add", "a.py", "c.md"]);
    run_git(dir.path(), &["rm", "b.py"]);
    run_git(dir.path(), &["commit", "-m", "c2"]);

    // Act (base_ref)
    let pr_changed = list_git_changed_files(dir.path(), Some("HEAD~1")).unwrap();

    // Assert
    assert_eq!(pr_changed, expected_wt);
}

#[test]
fn test_list_repo_files_ignores_parent_gitignore_and_keeps_nested_or_file_named_build_target() {
    // Arrange: parent dir has a .gitignore ignoring *.md; repo itself does not.
    let parent = TempDir::new().unwrap();
    fs::write(parent.path().join(".gitignore"), "*.md\n").unwrap();
    let repo = parent.path().join("subproject");
    fs::create_dir_all(repo.join("src/target")).unwrap();
    fs::create_dir_all(repo.join("target")).unwrap();
    fs::write(repo.join("docs.md"), "# Doc\n").unwrap();
    fs::write(repo.join("src/build"), "plain file named build\n").unwrap();
    fs::write(repo.join("src/target/mod.rs"), "pub fn ok() {}\n").unwrap();
    fs::write(repo.join("target/artifact.bin"), "ignored root target\n").unwrap();

    // Act
    let files = list_repo_files(&repo, &Config::default()).unwrap();

    // Assert
    assert_eq!(
        files,
        vec![
            "docs.md".to_owned(),
            "src/build".to_owned(),
            "src/target/mod.rs".to_owned(),
        ]
    );
}

#[test]
fn test_list_git_changed_files_in_monorepo_subdir_and_rejects_dash_base_ref() {
    // Arrange: git repo at outer root, claimlock project in packages/svc/
    let dir = TempDir::new().unwrap();
    init_git_repo(dir.path());
    let svc = dir.path().join("packages/svc");
    fs::create_dir_all(&svc).unwrap();
    fs::write(dir.path().join("root.md"), "root\n").unwrap();
    fs::write(svc.join(".claimlock.toml"), "").unwrap();
    fs::write(svc.join("app.py"), "X = 1\n").unwrap();
    run_git(dir.path(), &["add", "."]);
    run_git(dir.path(), &["commit", "-m", "c1"]);

    fs::write(dir.path().join("root.md"), "root changed\n").unwrap();
    fs::write(svc.join("app.py"), "X = 2\n").unwrap();

    // Act
    let wt = list_git_changed_files(&svc, None).unwrap();
    let dash_err = list_git_changed_files(&svc, Some("--output=/tmp/x")).unwrap_err();

    // Assert
    assert_eq!(wt, BTreeSet::from(["app.py".to_owned()]));
    assert!(matches!(dash_err, ClaimLockError::Usage(_)));

    // Commit and check base_ref from subdir
    run_git(dir.path(), &["add", "."]);
    run_git(dir.path(), &["commit", "-m", "c2"]);
    let pr = list_git_changed_files(&svc, Some("HEAD~1")).unwrap();
    assert_eq!(pr, BTreeSet::from(["app.py".to_owned()]));
}

#[test]
fn test_list_git_changed_files_ignores_diff_relative_and_tracks_renames() {
    // Arrange: enable diff.relative = true in git config and rename a file inside a subdir
    let dir = TempDir::new().unwrap();
    init_git_repo(dir.path());
    run_git(dir.path(), &["config", "diff.relative", "true"]);
    let svc = dir.path().join("packages/svc");
    fs::create_dir_all(&svc).unwrap();
    fs::write(svc.join("old.py"), "A = 1\n").unwrap();
    run_git(dir.path(), &["add", "."]);
    run_git(dir.path(), &["commit", "-m", "c1"]);

    run_git(
        dir.path(),
        &["mv", "packages/svc/old.py", "packages/svc/new.py"],
    );
    let wt_expected = BTreeSet::from(["old.py".to_owned(), "new.py".to_owned()]);

    // Act (worktree rename)
    let wt = list_git_changed_files(&svc, None).unwrap();

    // Assert
    assert_eq!(wt, wt_expected);

    // Act (committed rename with diff.relative = true)
    run_git(dir.path(), &["commit", "-m", "rename"]);
    let pr = list_git_changed_files(&svc, Some("HEAD~1")).unwrap();

    // Assert
    assert_eq!(pr, wt_expected);
}

#[test]
fn test_run_git_with_timeout_rejects_slow_cmd() {
    // Arrange
    let dir = TempDir::new().unwrap();

    // Act & Assert: zero timeout fails closed deterministically with timeout message
    let err = run_git_with_timeout(dir.path(), &["--version"], Duration::ZERO).unwrap_err();
    assert!(matches!(err, ClaimLockError::Git(_)));
    assert!(
        err.to_string().contains("timed out"),
        "expected timeout error, got {err}"
    );

    // Also verify a genuinely sleeping child process is killed when a positive timeout expires
    #[cfg(unix)]
    let child = Command::new("sh")
        .args(["-c", "sleep 5"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    #[cfg(windows)]
    let child = Command::new("cmd")
        .args(["/C", "ping -n 6 127.0.0.1 >NUL"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let slow_err = wait_child_with_timeout(child, "slow", Duration::from_millis(80)).unwrap_err();
    assert!(matches!(slow_err, ClaimLockError::Git(_)));
    assert!(
        slow_err.to_string().contains("timed out"),
        "expected timeout error for slow child, got {slow_err}"
    );
}

#[test]
fn test_list_repo_files_skips_git_file() {
    // Arrange: simulate worktree/submodule `.git` regular file + nested submodule `.git` file
    let outer = TempDir::new().unwrap();
    let repo = outer.path().join("repo");
    fs::create_dir_all(repo.join("src/nested")).unwrap();
    fs::create_dir_all(repo.join("vendor/sub")).unwrap();
    fs::write(repo.join(".git"), "gitdir: ../.git/worktrees/wt\n").unwrap();
    fs::write(
        repo.join("vendor/sub/.git"),
        "gitdir: ../../.git/modules/sub\n",
    )
    .unwrap();
    fs::write(repo.join("src/nested/app.py"), "X = 1\n").unwrap();

    // Act
    let files = list_repo_files(&repo, &Config::default()).unwrap();

    // Assert: neither root nor nested `.git` regular file is emitted
    assert_eq!(files, vec!["src/nested/app.py".to_owned()]);
}

#[test]
fn test_list_repo_files_skips_case_variant_git_and_root_lockfile_only() {
    // Arrange
    let dir = TempDir::new().unwrap();
    fs::create_dir_all(dir.path().join(".GIT")).unwrap();
    fs::write(dir.path().join(".GIT/config"), "[core]\n").unwrap();
    fs::write(dir.path().join("CLAIMLOCK.LOCK"), "version = 1\n").unwrap();
    fs::create_dir_all(dir.path().join("docs")).unwrap();
    fs::write(dir.path().join("docs/claimlock.lock"), "nested ok\n").unwrap();
    fs::create_dir_all(dir.path().join("src")).unwrap();
    fs::write(dir.path().join("src/app.py"), "X = 1\n").unwrap();

    #[cfg(unix)]
    {
        fs::create_dir_all(dir.path().join("sub/.git.")).unwrap();
        fs::write(dir.path().join("sub/.git./HEAD"), "ref: refs/heads/main\n").unwrap();
    }

    // Act
    let files = list_repo_files(dir.path(), &Config::default()).unwrap();

    // Assert: `.GIT`, `.git.`, and root `CLAIMLOCK.LOCK` are skipped; nested `docs/claimlock.lock` kept
    assert_eq!(
        files,
        vec!["docs/claimlock.lock".to_owned(), "src/app.py".to_owned()]
    );
}

#[test]
fn test_scope_tree_filter_ancestor_matching_and_descent() {
    // Arrange
    let filter = ScopeTreeFilter::new(&[
        "src/auth/".to_owned(),
        "docs/README.md".to_owned(),
        "a/b/c".to_owned(),
    ]);

    // Assert
    assert!(filter.matches_path("src/auth"));
    assert!(filter.matches_path("src/auth/login.rs"));
    assert!(filter.matches_path("src/auth/v2/token.rs"));
    assert!(!filter.matches_path("src/auth_extra/login.rs"));
    assert!(!filter.matches_path("src"));

    assert!(filter.should_descend_dir("src"));
    assert!(filter.should_descend_dir("src/auth"));
    assert!(filter.should_descend_dir("src/auth/v2"));
    assert!(filter.should_descend_dir("docs"));
    assert!(filter.should_descend_dir("a"));
    assert!(filter.should_descend_dir("a/b"));
    assert!(!filter.should_descend_dir("other"));

    assert!(filter.matches_path("docs/README.md"));
    assert!(!filter.matches_path("docs/other.md"));
}

#[test]
fn test_list_repo_files_prunes_excluded_directories_before_descent() {
    // Arrange
    let dir = TempDir::new().unwrap();
    fs::create_dir_all(dir.path().join("vendor/blocked")).unwrap();
    fs::write(dir.path().join("vendor/lib.rs"), "pub fn v() {}\n").unwrap();
    fs::create_dir_all(dir.path().join("src/generated")).unwrap();
    fs::write(dir.path().join("src/generated/out.rs"), "// gen\n").unwrap();
    fs::create_dir_all(dir.path().join("src/vendor")).unwrap();
    fs::write(dir.path().join("src/vendor/keep.rs"), "pub fn k() {}\n").unwrap();
    fs::write(dir.path().join("src/app.rs"), "fn main() {}\n").unwrap();

    let mut cfg = Config::default();
    cfg.scan.exclude = vec!["vendor/**".to_owned(), "**/generated/**".to_owned()];

    // On Unix, make `vendor/blocked` unreadable to prove `vendor` is pruned before readdir.
    #[cfg(unix)]
    let blocked_dir = dir.path().join("vendor/blocked");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&blocked_dir, fs::Permissions::from_mode(0o000)).unwrap();
    }

    // Act
    let files = list_repo_files(dir.path(), &cfg);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&blocked_dir, fs::Permissions::from_mode(0o755)).unwrap();
    }

    // Assert
    assert_eq!(
        files.unwrap(),
        vec!["src/app.rs".to_owned(), "src/vendor/keep.rs".to_owned()]
    );
}

#[test]
fn test_list_git_changed_files_tracks_submodules_in_diff() {
    // Arrange: create a repo with a gitlink (mode 160000) submodule entry updated between commits
    let dir = TempDir::new().unwrap();
    init_git_repo(dir.path());
    fs::write(dir.path().join("app.py"), "X = 1\n").unwrap();
    run_git(dir.path(), &["add", "app.py"]);
    run_git(
        dir.path(),
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            "160000,1111111111111111111111111111111111111111,submod",
        ],
    );
    run_git(dir.path(), &["commit", "-m", "c1"]);

    fs::write(dir.path().join("app.py"), "X = 2\n").unwrap();
    run_git(dir.path(), &["add", "app.py"]);
    run_git(
        dir.path(),
        &[
            "update-index",
            "--cacheinfo",
            "160000,2222222222222222222222222222222222222222,submod",
        ],
    );
    run_git(dir.path(), &["commit", "-m", "c2"]);

    // Act
    let changed = list_git_changed_files(dir.path(), Some("HEAD~1")).unwrap();

    // Assert: submodule pointer change is reported so `--base` checks bindings inside `submod/`
    assert_eq!(
        changed,
        BTreeSet::from(["app.py".to_owned(), "submod".to_owned()])
    );
}

#[cfg(unix)]
#[test]
fn test_wait_child_with_timeout_bounds_inherited_grandchild_pipe_fd() {
    // Arrange: `sh` exits immediately while its background `sleep 5` holds stdout/stderr open
    let child = Command::new("sh")
        .args(["-c", "sleep 5 &"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let start = Instant::now();

    // Act: generous timeout ensures `sh` exits well before deadline and timeout hits pipe close
    let err = wait_child_with_timeout(child, "fd-hold", Duration::from_millis(500)).unwrap_err();
    let elapsed = start.elapsed();

    // Assert: fails with pipe-wait timeout well before grandchild finishes sleeping
    assert!(matches!(err, ClaimLockError::Git(_)));
    assert!(
        err.to_string().contains("output pipes"),
        "expected output-pipe timeout error, got {err}"
    );
    assert!(
        elapsed < Duration::from_secs(3),
        "expected pipe wait to time out quickly, took {elapsed:?}"
    );
}

#[test]
fn test_record_parallel_walk_error_selects_lexicographically_smallest() {
    // Arrange
    let shared_a = Mutex::new(None);
    let shared_b = Mutex::new(None);

    // Act: insert in opposite arrival orders
    record_parallel_walk_error(&shared_a, "walk error: z_dir".to_owned());
    record_parallel_walk_error(&shared_a, "walk error: a_dir".to_owned());
    record_parallel_walk_error(&shared_a, "walk error: m_dir".to_owned());

    record_parallel_walk_error(&shared_b, "walk error: a_dir".to_owned());
    record_parallel_walk_error(&shared_b, "walk error: z_dir".to_owned());

    // Assert
    assert_eq!(
        shared_a.into_inner().unwrap().as_deref(),
        Some("walk error: a_dir")
    );
    assert_eq!(
        shared_b.into_inner().unwrap().as_deref(),
        Some("walk error: a_dir")
    );
}

#[cfg(unix)]
#[test]
fn test_list_repo_files_allows_unix_escaped_slash_before_globstar_exclude() {
    // Arrange: valid Unix globset pattern `foo\/**` whose stripped dir prefix `foo\` has a dangling escape
    let dir = TempDir::new().unwrap();
    fs::create_dir_all(dir.path().join("foo")).unwrap();
    fs::create_dir_all(dir.path().join("src")).unwrap();
    fs::write(dir.path().join("foo/ignored.rs"), "fn ignored() {}\n").unwrap();
    fs::write(dir.path().join("src/app.rs"), "fn main() {}\n").unwrap();

    let mut cfg = Config::default();
    cfg.scan.exclude = vec![r"foo\/**".to_owned()];

    // Act
    let prune = build_dir_prune_globset(&cfg.scan.exclude).unwrap();
    let files = list_repo_files(dir.path(), &cfg).unwrap();

    // Assert
    assert!(prune.is_none());
    assert_eq!(files, vec!["src/app.rs".to_owned()]);
}

#[test]
fn test_monorepo_subdir_respects_enclosing_gitignore_and_exclude_while_nongit_ignores_parent() {
    // Arrange 1: real git monorepo with root `.gitignore`, `.git/info/exclude`, and `sub/` package
    let mono = TempDir::new().unwrap();
    init_git_repo(mono.path());
    fs::write(mono.path().join(".gitignore"), "ignored_by_root.md\n").unwrap();
    fs::write(
        mono.path().join(".git/info/exclude"),
        "ignored_by_info.md\n",
    )
    .unwrap();
    let sub = mono.path().join("packages/sub");
    fs::create_dir_all(&sub).unwrap();
    fs::write(sub.join("kept.md"), "ok\n").unwrap();
    fs::write(sub.join("ignored_by_root.md"), "skip\n").unwrap();
    fs::write(sub.join("ignored_by_info.md"), "skip\n").unwrap();

    // Arrange 2: non-git project nested inside a parent directory containing `.gitignore`
    let outer = TempDir::new().unwrap();
    fs::write(
        outer.path().join(".gitignore"),
        "should_remain_visible.md\n",
    )
    .unwrap();
    let standalone = outer.path().join("standalone");
    fs::create_dir_all(&standalone).unwrap();
    fs::write(standalone.join("should_remain_visible.md"), "keep\n").unwrap();

    let cfg = Config::default();

    // Act
    let mono_files = list_repo_files(&sub, &cfg).unwrap();
    let standalone_files = list_repo_files(&standalone, &cfg).unwrap();

    // Assert
    assert_eq!(mono_files, vec!["kept.md".to_owned()]);
    assert_eq!(
        standalone_files,
        vec!["should_remain_visible.md".to_owned()]
    );
}

#[cfg(target_os = "macos")]
#[test]
fn test_macos_nfd_paths_normalize_to_nfc_for_walk_and_git_changed_files() {
    // Arrange: git repo with an NFD-encoded filename (`cafe\u{0301}.md`)
    let dir = TempDir::new().unwrap();
    init_git_repo(dir.path());
    fs::create_dir_all(dir.path().join("docs")).unwrap();
    let nfd_name = "cafe\u{0301}.md";
    let nfc_rel = "docs/caf\u{00e9}.md";
    fs::write(dir.path().join("docs").join(nfd_name), "hello\n").unwrap();

    // Act
    let walked = list_repo_files(dir.path(), &Config::default()).unwrap();
    let changed = list_git_changed_files(dir.path(), None).unwrap();

    // Assert: both repo walker and git status emit identical NFC paths
    assert_eq!(walked, vec![nfc_rel.to_owned()]);
    assert!(
        changed.contains(nfc_rel),
        "expected NFC path {nfc_rel:?} in git_changed_files: {changed:?}"
    );
}

#[cfg(unix)]
#[test]
fn test_unix_backslash_filename_matches_between_repo_walk_and_git_changed_files() {
    // Arrange: git repo with literal `\` in a Unix filename
    let dir = TempDir::new().unwrap();
    init_git_repo(dir.path());
    let name = r"d\x.md";
    fs::write(dir.path().join(name), "hello\n").unwrap();

    // Act
    let walked = list_repo_files(dir.path(), &Config::default()).unwrap();
    let changed = list_git_changed_files(dir.path(), None).unwrap();

    // Assert: git status preserves literal `\` on Unix so --changed-only matches walked sources
    assert_eq!(walked, vec![name.to_owned()]);
    assert!(
        changed.contains(name),
        "expected {name:?} in git changed files: {changed:?}"
    );
}
