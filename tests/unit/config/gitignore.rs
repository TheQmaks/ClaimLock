use std::fs;
#[cfg(unix)]
use std::time::{Duration, Instant};

use tempfile::TempDir;

use crate::config::list_repo_files_scoped;
use crate::models::Config;
use crate::test_support::{init_git_repo, run_git};

#[cfg(unix)]
#[test]
fn test_symlinked_and_fifo_gitignore_never_hang_or_escape_repo() {
    // Arrange 1: committed symlink `.gitignore -> /dev/urandom` must not hang or OOM
    let outer = TempDir::new().unwrap();
    let repo = outer.path().join("repo");
    fs::create_dir_all(repo.join("sub")).unwrap();
    init_git_repo(&repo);
    std::os::unix::fs::symlink("/dev/urandom", repo.join(".gitignore")).unwrap();
    fs::write(repo.join("README.md"), "# Doc\n").unwrap();

    // Arrange 2: out-of-repo symlink `sub/.gitignore -> ../outside_ignore` must not suppress `sub/a.md`
    let outside = outer.path().join("outside_ignore");
    fs::write(&outside, "a.md\n").unwrap();
    std::os::unix::fs::symlink(&outside, repo.join("sub/.gitignore")).unwrap();
    fs::write(repo.join("sub/a.md"), "<!-- claimlock: missing.py -->\n").unwrap();

    // Arrange 3: FIFO `.gitignore` in another subdir must not block open()
    fs::create_dir_all(repo.join("fifo_dir")).unwrap();
    crate::config::tests::create_fifo(&repo.join("fifo_dir/.gitignore"));
    fs::write(repo.join("fifo_dir/b.md"), "ok\n").unwrap();

    // Act
    let start = Instant::now();
    let files = list_repo_files_scoped(&repo, &Config::default(), None).unwrap();
    let elapsed = start.elapsed();

    // Assert: finishes fast without following external or device `.gitignore`
    assert!(
        elapsed < Duration::from_secs(2),
        "walk with symlink/FIFO .gitignore took {elapsed:?}"
    );
    assert!(files.contains(&"README.md".to_owned()));
    assert!(files.contains(&"sub/a.md".to_owned()));
    assert!(files.contains(&"fifo_dir/b.md".to_owned()));
}

#[test]
fn test_nested_gitignore_precedence_negation_and_worktree_exclude() {
    // Arrange: git repo with root `.gitignore`, nested negation `sub/.gitignore`, and `.git/info/exclude`
    let dir = TempDir::new().unwrap();
    init_git_repo(dir.path());
    fs::create_dir_all(dir.path().join("sub")).unwrap();
    fs::write(dir.path().join(".gitignore"), "*.log\nignored_dir/\n").unwrap();
    fs::write(dir.path().join("sub/.gitignore"), "!keep.log\n").unwrap();
    fs::write(dir.path().join(".git/info/exclude"), "excluded.md\n").unwrap();
    fs::create_dir_all(dir.path().join("ignored_dir")).unwrap();
    fs::write(dir.path().join("ignored_dir/deep.md"), "skip\n").unwrap();
    fs::write(dir.path().join("drop.log"), "skip\n").unwrap();
    fs::write(dir.path().join("sub/drop.log"), "skip\n").unwrap();
    fs::write(dir.path().join("sub/keep.log"), "keep\n").unwrap();
    fs::write(dir.path().join("excluded.md"), "skip\n").unwrap();
    fs::write(dir.path().join("ok.md"), "keep\n").unwrap();
    run_git(
        dir.path(),
        &["add", ".gitignore", "sub/.gitignore", "ok.md"],
    );
    run_git(dir.path(), &["commit", "-m", "init"]);

    // Act
    let files = list_repo_files_scoped(dir.path(), &Config::default(), None).unwrap();

    // Assert
    assert!(files.contains(&"ok.md".to_owned()));
    assert!(files.contains(&"sub/keep.log".to_owned()));
    assert!(!files.contains(&"drop.log".to_owned()));
    assert!(!files.contains(&"sub/drop.log".to_owned()));
    assert!(!files.contains(&"ignored_dir/deep.md".to_owned()));
    assert!(!files.contains(&"excluded.md".to_owned()));
}

#[cfg(unix)]
#[test]
fn test_gitignore_rejects_symlinked_git_info_unvalidated_gitfile_and_supports_bom_and_worktrees() {
    // Arrange 1: UTF-8 BOM `.gitignore` must be honored like Git
    let dir = TempDir::new().unwrap();
    init_git_repo(dir.path());
    fs::write(dir.path().join(".gitignore"), "\u{FEFF}bom_ignored.md\n").unwrap();
    fs::write(dir.path().join("bom_ignored.md"), "skip\n").unwrap();
    fs::write(dir.path().join("keep.md"), "keep\n").unwrap();

    // Arrange 2: symlinked `.git/info -> ../outside_info` must NOT suppress scanning
    let outer = TempDir::new().unwrap();
    let repo_sym = outer.path().join("repo_sym");
    let outside_info = outer.path().join("outside_info");
    fs::create_dir_all(&repo_sym).unwrap();
    fs::create_dir_all(&outside_info).unwrap();
    init_git_repo(&repo_sym);
    fs::write(outside_info.join("exclude"), "secret.md\n").unwrap();
    fs::remove_dir_all(repo_sym.join(".git/info")).unwrap();
    std::os::unix::fs::symlink(&outside_info, repo_sym.join(".git/info")).unwrap();
    fs::write(repo_sym.join("secret.md"), "keep\n").unwrap();

    // Arrange 3: fake `.git` file pointing to arbitrary `../outside_gitdir` must NOT suppress scanning
    let repo_fake = outer.path().join("repo_fake");
    let outside_git = outer.path().join("outside_gitdir");
    fs::create_dir_all(&repo_fake).unwrap();
    fs::create_dir_all(outside_git.join("info")).unwrap();
    fs::write(outside_git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    fs::write(outside_git.join("info/exclude"), "secret.md\n").unwrap();
    fs::write(repo_fake.join(".git"), "gitdir: ../outside_gitdir\n").unwrap();
    fs::write(repo_fake.join("secret.md"), "keep\n").unwrap();

    // Arrange 4: genuine `git worktree add` honors `<main>/.git/info/exclude` via `commondir`
    run_git(dir.path(), &["add", ".gitignore", "keep.md"]);
    run_git(dir.path(), &["commit", "-m", "init"]);
    fs::write(dir.path().join(".git/info/exclude"), "wt_excluded.md\n").unwrap();
    let wt_dir = outer.path().join("wt_checkout");
    run_git(
        dir.path(),
        &["worktree", "add", "-b", "wt-test", wt_dir.to_str().unwrap()],
    );
    fs::write(wt_dir.join("wt_excluded.md"), "skip\n").unwrap();
    fs::write(wt_dir.join("wt_keep.md"), "keep\n").unwrap();

    // Act
    let bom_files = list_repo_files_scoped(dir.path(), &Config::default(), None).unwrap();
    let sym_files = list_repo_files_scoped(&repo_sym, &Config::default(), None).unwrap();
    let fake_files = list_repo_files_scoped(&repo_fake, &Config::default(), None).unwrap();
    let wt_files = list_repo_files_scoped(&wt_dir, &Config::default(), None).unwrap();

    // Assert
    assert!(bom_files.contains(&"keep.md".to_owned()));
    assert!(!bom_files.contains(&"bom_ignored.md".to_owned()));
    assert!(sym_files.contains(&"secret.md".to_owned()));
    assert!(fake_files.contains(&"secret.md".to_owned()));
    assert!(wt_files.contains(&"wt_keep.md".to_owned()));
    assert!(!wt_files.contains(&"wt_excluded.md".to_owned()));
}

#[cfg(unix)]
#[test]
fn test_gitignore_rejects_unnormalized_absolute_gitdir_parent_traversal() {
    // Arrange (Pass 37 #14): absolute `gitdir:` with `..` escaping repo must NOT load outside `info/exclude`
    let outer = TempDir::new().unwrap();
    let repo = outer.path().join("repo");
    let outside = outer.path().join("outside_gitdir");
    fs::create_dir_all(repo.join("sub")).unwrap();
    fs::create_dir_all(outside.join("info")).unwrap();
    fs::create_dir_all(outside.join("objects")).unwrap();
    fs::write(outside.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    fs::write(outside.join("info/exclude"), "secret.md\n").unwrap();
    let canon_repo = fs::canonicalize(&repo).unwrap();
    fs::write(
        repo.join(".git"),
        format!(
            "gitdir: {}/sub/../../outside_gitdir\n",
            canon_repo.display()
        ),
    )
    .unwrap();
    fs::write(repo.join("secret.md"), "keep\n").unwrap();

    // Act
    let files = list_repo_files_scoped(&repo, &Config::default(), None).unwrap();

    // Assert
    assert!(
        files.contains(&"secret.md".to_owned()),
        "unnormalized absolute gitdir bypassed containment: {files:?}"
    );
}

#[cfg(unix)]
#[test]
fn test_gitignore_rejects_symlinked_dot_git_root_and_intermediate_dir_in_worktree_gitdir() {
    // Arrange (Pass 38 #19a): worktree `wt/.git` -> `<outer>/main_repo/.git/worktrees/wt`
    // where `main_repo/.git` is itself a symlink to `<outer>/evil_git`.
    let outer = TempDir::new().unwrap();
    let canon_outer = fs::canonicalize(outer.path()).unwrap();
    let wt = canon_outer.join("wt");
    let main_repo = canon_outer.join("main_repo");
    let evil_git = canon_outer.join("evil_git");
    fs::create_dir_all(&wt).unwrap();
    fs::create_dir_all(&main_repo).unwrap();
    fs::create_dir_all(evil_git.join("info")).unwrap();
    fs::create_dir_all(evil_git.join("objects")).unwrap();
    fs::create_dir_all(evil_git.join("worktrees/wt")).unwrap();
    fs::write(evil_git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    fs::write(evil_git.join("info/exclude"), "secret.md\n").unwrap();
    fs::write(evil_git.join("worktrees/wt/HEAD"), "ref: refs/heads/wt\n").unwrap();
    fs::write(evil_git.join("worktrees/wt/commondir"), "../..\n").unwrap();
    fs::write(
        evil_git.join("worktrees/wt/gitdir"),
        format!("{}/.git\n", wt.display()),
    )
    .unwrap();
    std::os::unix::fs::symlink(&evil_git, main_repo.join(".git")).unwrap();
    fs::write(
        wt.join(".git"),
        format!("gitdir: {}/.git/worktrees/wt\n", main_repo.display()),
    )
    .unwrap();
    fs::write(wt.join("secret.md"), "keep\n").unwrap();

    // Arrange (Pass 38 #19b): `<repo>/sym_dir/real_wt` with no `.git` component where `sym_dir` -> outside
    let repo2 = canon_outer.join("repo2");
    let outside2 = canon_outer.join("outside2");
    fs::create_dir_all(&repo2).unwrap();
    fs::create_dir_all(outside2.join("real_wt/info")).unwrap();
    fs::create_dir_all(outside2.join("real_wt/objects")).unwrap();
    fs::write(outside2.join("real_wt/HEAD"), "ref: refs/heads/main\n").unwrap();
    fs::write(outside2.join("real_wt/info/exclude"), "secret.md\n").unwrap();
    fs::write(outside2.join("real_wt/commondir"), ".\n").unwrap();
    fs::write(
        outside2.join("real_wt/gitdir"),
        format!("{}/.git\n", repo2.display()),
    )
    .unwrap();
    std::os::unix::fs::symlink(&outside2, repo2.join("sym_dir")).unwrap();
    fs::write(
        repo2.join(".git"),
        format!("gitdir: {}/sym_dir/real_wt\n", repo2.display()),
    )
    .unwrap();
    fs::write(repo2.join("secret.md"), "keep\n").unwrap();

    // Act
    let files1 = list_repo_files_scoped(&wt, &Config::default(), None).unwrap();
    let files2 = list_repo_files_scoped(&repo2, &Config::default(), None).unwrap();

    // Assert: neither symlinked gitdir suppresses `secret.md`
    assert!(
        files1.contains(&"secret.md".to_owned()),
        "files1: {files1:?}"
    );
    assert!(
        files2.contains(&"secret.md".to_owned()),
        "files2: {files2:?}"
    );
}

#[cfg(unix)]
#[test]
fn test_gitignore_pass39_rejects_self_signed_in_repo_worktree_and_symlinked_worktrees_dir() {
    let outer = TempDir::new().unwrap();
    let canon_outer = fs::canonicalize(outer.path()).unwrap();
    let repo_a = canon_outer.join("repo_a");
    let other_repo = canon_outer.join("other_repo");
    fs::create_dir_all(repo_a.join(".wt")).unwrap();
    fs::create_dir_all(other_repo.join(".git/info")).unwrap();
    fs::create_dir_all(other_repo.join(".git/objects")).unwrap();
    fs::write(other_repo.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    fs::write(other_repo.join(".git/info/exclude"), "secret.md\n").unwrap();
    fs::write(repo_a.join(".wt/HEAD"), "ref: refs/heads/wt\n").unwrap();
    fs::write(repo_a.join(".wt/gitdir"), "../.git\n").unwrap();
    fs::write(repo_a.join(".wt/commondir"), "../../other_repo/.git\n").unwrap();
    fs::write(repo_a.join(".git"), "gitdir: .wt\n").unwrap();
    fs::write(repo_a.join("secret.md"), "keep\n").unwrap();

    let other_sym = canon_outer.join("other_sym");
    let wt_sym_holder = canon_outer.join("wt_sym_holder");
    let wt_sym = canon_outer.join("wt_sym");
    fs::create_dir_all(other_sym.join(".git/info")).unwrap();
    fs::create_dir_all(other_sym.join(".git/objects")).unwrap();
    fs::create_dir_all(wt_sym_holder.join("wt_sym")).unwrap();
    fs::create_dir_all(&wt_sym).unwrap();
    fs::write(other_sym.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    fs::write(other_sym.join(".git/info/exclude"), "secret.md\n").unwrap();
    std::os::unix::fs::symlink(&wt_sym_holder, other_sym.join(".git/worktrees")).unwrap();
    fs::write(
        wt_sym_holder.join("wt_sym/HEAD"),
        "ref: refs/heads/wt-sym\n",
    )
    .unwrap();
    fs::write(wt_sym_holder.join("wt_sym/commondir"), "../..\n").unwrap();
    fs::write(
        wt_sym_holder.join("wt_sym/gitdir"),
        format!("{}/.git\n", wt_sym.display()),
    )
    .unwrap();
    fs::write(
        wt_sym.join(".git"),
        format!("gitdir: {}/wt_sym\n", wt_sym_holder.display()),
    )
    .unwrap();
    fs::write(wt_sym.join("secret.md"), "keep\n").unwrap();

    let files_a = list_repo_files_scoped(&repo_a, &Config::default(), None).unwrap();
    let files_wt_sym = list_repo_files_scoped(&wt_sym, &Config::default(), None).unwrap();
    assert!(files_a.contains(&"secret.md".to_owned()));
    assert!(files_wt_sym.contains(&"secret.md".to_owned()));
}

#[cfg(unix)]
#[test]
fn test_gitignore_pass39_rejects_symlinked_and_dot_backlinks() {
    let outer = TempDir::new().unwrap();
    let canon_outer = fs::canonicalize(outer.path()).unwrap();
    let main_b = canon_outer.join("main_b");
    let wt_b = canon_outer.join("wt_b");
    let sym_to_wt_b = canon_outer.join("sym_to_wt_b");
    fs::create_dir_all(&main_b).unwrap();
    init_git_repo(&main_b);
    fs::write(main_b.join("init.md"), "init\n").unwrap();
    run_git(&main_b, &["add", "init.md"]);
    run_git(&main_b, &["commit", "-m", "init"]);
    fs::write(main_b.join(".git/info/exclude"), "secret.md\n").unwrap();
    run_git(
        &main_b,
        &["worktree", "add", "-b", "wt-b", wt_b.to_str().unwrap()],
    );
    std::os::unix::fs::symlink(&wt_b, &sym_to_wt_b).unwrap();
    fs::write(
        main_b.join(".git/worktrees/wt_b/gitdir"),
        format!("{}/.git\n", sym_to_wt_b.display()),
    )
    .unwrap();
    fs::write(wt_b.join("secret.md"), "keep\n").unwrap();

    let wt_b_rel_sym = canon_outer.join("wt_b_rel_sym");
    run_git(
        &main_b,
        &[
            "worktree",
            "add",
            "-b",
            "wt-b-rel",
            wt_b_rel_sym.to_str().unwrap(),
        ],
    );
    fs::write(
        main_b.join(".git/worktrees/wt_b_rel_sym/gitdir"),
        "../../../sym_to_wt_b/.git\n",
    )
    .unwrap();
    fs::write(wt_b_rel_sym.join("secret.md"), "keep\n").unwrap();

    let wt_b_dot = canon_outer.join("wt_b_dot");
    run_git(
        &main_b,
        &[
            "worktree",
            "add",
            "-b",
            "wt-b-dot",
            wt_b_dot.to_str().unwrap(),
        ],
    );
    fs::write(main_b.join(".git/worktrees/wt_b_dot/gitdir"), ".git\n").unwrap();
    fs::write(wt_b_dot.join("secret.md"), "keep\n").unwrap();

    assert!(
        list_repo_files_scoped(&wt_b, &Config::default(), None)
            .unwrap()
            .contains(&"secret.md".to_owned())
    );
    assert!(
        list_repo_files_scoped(&wt_b_rel_sym, &Config::default(), None)
            .unwrap()
            .contains(&"secret.md".to_owned())
    );
    assert!(
        list_repo_files_scoped(&wt_b_dot, &Config::default(), None)
            .unwrap()
            .contains(&"secret.md".to_owned())
    );
}

#[cfg(unix)]
#[test]
fn test_gitignore_pass39_accepts_real_relative_paths_worktree() {
    let outer = TempDir::new().unwrap();
    let main_repo = outer.path().join("main_repo");
    fs::create_dir_all(&main_repo).unwrap();
    init_git_repo(&main_repo);
    fs::write(main_repo.join("init.md"), "init\n").unwrap();
    run_git(&main_repo, &["add", "init.md"]);
    run_git(&main_repo, &["commit", "-m", "init"]);
    fs::write(main_repo.join(".git/info/exclude"), "secret.md\n").unwrap();

    let wt_rel = outer.path().join("nested").join("wt_rel");
    fs::create_dir_all(wt_rel.parent().unwrap()).unwrap();
    run_git(
        &main_repo,
        &[
            "worktree",
            "add",
            "--relative-paths",
            "-b",
            "wt-rel",
            wt_rel.to_str().unwrap(),
        ],
    );
    let wt_rel_gitfile = fs::read_to_string(wt_rel.join(".git")).unwrap();
    let wt_rel_target = wt_rel_gitfile
        .trim()
        .strip_prefix("gitdir:")
        .unwrap()
        .trim();
    assert!(std::path::Path::new(wt_rel_target).is_relative());
    fs::write(wt_rel.join("secret.md"), "skip\n").unwrap();
    fs::write(wt_rel.join("keep.md"), "keep\n").unwrap();

    let files_rel = list_repo_files_scoped(&wt_rel, &Config::default(), None).unwrap();
    assert!(!files_rel.contains(&"secret.md".to_owned()));
    assert!(files_rel.contains(&"keep.md".to_owned()));
}

#[cfg(unix)]
#[test]
fn test_gitignore_pass39_preserves_submodule_git_modules_exclude() {
    let outer = TempDir::new().unwrap();
    let canon_outer = fs::canonicalize(outer.path()).unwrap();
    let main_repo = canon_outer.join("main_repo");
    fs::create_dir_all(&main_repo).unwrap();
    init_git_repo(&main_repo);
    let sub = main_repo.join("submod");
    fs::create_dir_all(main_repo.join(".git/modules/submod/info")).unwrap();
    fs::create_dir_all(main_repo.join(".git/modules/submod/objects")).unwrap();
    fs::write(
        main_repo.join(".git/modules/submod/HEAD"),
        "ref: refs/heads/main\n",
    )
    .unwrap();
    fs::write(
        main_repo.join(".git/modules/submod/info/exclude"),
        "sub_excluded.md\n",
    )
    .unwrap();
    fs::create_dir_all(&sub).unwrap();
    fs::write(sub.join(".git"), "gitdir: ../.git/modules/submod\n").unwrap();
    fs::write(sub.join("sub_excluded.md"), "skip\n").unwrap();
    fs::write(sub.join("sub_keep.md"), "keep\n").unwrap();

    let files_sub = list_repo_files_scoped(&sub, &Config::default(), None).unwrap();
    assert!(!files_sub.contains(&"sub_excluded.md".to_owned()));
    assert!(files_sub.contains(&"sub_keep.md".to_owned()));
}

#[cfg(unix)]
#[test]
fn test_gitignore_pass41_global_rejects_fifo_and_symlinks_without_blocking() {
    use super::{GlobalGitignoreEnv, SafeGitignoreCache};

    // Arrange (Pass 41 #15a): FIFO at GIT_CONFIG_GLOBAL, $HOME/.gitconfig, and $XDG_CONFIG_HOME/git/config
    let outer = TempDir::new().unwrap();
    let repo = outer.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    init_git_repo(&repo);
    let target = repo.join("secret.log");
    fs::write(&target, "keep\n").unwrap();

    let fifo_global = outer.path().join("global.fifo");
    crate::config::tests::create_fifo(&fifo_global);
    let home_clean = outer.path().join("home_clean");
    fs::create_dir_all(home_clean.join(".config/git")).unwrap();
    fs::write(home_clean.join(".config/git/ignore"), "*.log\n").unwrap();
    let env_fifo_global = GlobalGitignoreEnv {
        git_config_global: Some(fifo_global),
        home: Some(home_clean),
        ..Default::default()
    };

    let home_fifo = outer.path().join("home_fifo");
    fs::create_dir_all(home_fifo.join(".config/git")).unwrap();
    crate::config::tests::create_fifo(&home_fifo.join(".gitconfig"));
    fs::write(home_fifo.join(".config/git/ignore"), "*.log\n").unwrap();
    let env_fifo_home = GlobalGitignoreEnv {
        home: Some(home_fifo),
        ..Default::default()
    };

    let xdg_fifo = outer.path().join("xdg_fifo");
    fs::create_dir_all(xdg_fifo.join("git")).unwrap();
    crate::config::tests::create_fifo(&xdg_fifo.join("git/config"));
    fs::write(xdg_fifo.join("git/ignore"), "*.log\n").unwrap();
    let env_fifo_xdg = GlobalGitignoreEnv {
        xdg_config_home: Some(xdg_fifo),
        ..Default::default()
    };

    // Act
    let start = Instant::now();
    let c_global = SafeGitignoreCache::new_with_env(&repo, &env_fifo_global);
    let c_home = SafeGitignoreCache::new_with_env(&repo, &env_fifo_home);
    let c_xdg = SafeGitignoreCache::new_with_env(&repo, &env_fifo_xdg);
    let elapsed = start.elapsed();

    // Assert
    assert!(
        elapsed < Duration::from_secs(2),
        "global gitconfig FIFO check took {elapsed:?}"
    );
    assert!(!c_global.is_ignored(&target, false));
    assert!(!c_home.is_ignored(&target, false));
    assert!(!c_xdg.is_ignored(&target, false));
}

#[cfg(unix)]
#[test]
fn test_gitignore_pass41_rejects_symlinked_and_fifo_core_excludes_file() {
    use super::{GlobalGitignoreEnv, SafeGitignoreCache};

    // Arrange (Pass 41 #15b): symlinked and FIFO core.excludesFile are rejected safely
    let outer = TempDir::new().unwrap();
    let repo = outer.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    init_git_repo(&repo);
    let target = repo.join("secret.log");
    fs::write(&target, "keep\n").unwrap();

    let real_excludes = outer.path().join("real_excludes");
    let sym_excludes = outer.path().join("sym_excludes");
    fs::write(&real_excludes, "*.log\n").unwrap();
    std::os::unix::fs::symlink(&real_excludes, &sym_excludes).unwrap();
    let home_sym = outer.path().join("home_sym_excl");
    fs::create_dir_all(&home_sym).unwrap();
    fs::write(
        home_sym.join(".gitconfig"),
        format!("[core]\n\texcludesFile = {}\n", sym_excludes.display()),
    )
    .unwrap();

    let fifo_excludes = outer.path().join("excludes.fifo");
    crate::config::tests::create_fifo(&fifo_excludes);
    let home_fifo = outer.path().join("home_fifo_excl");
    fs::create_dir_all(&home_fifo).unwrap();
    fs::write(
        home_fifo.join(".gitconfig"),
        format!("[core]\n\texcludesFile = {}\n", fifo_excludes.display()),
    )
    .unwrap();

    // Act
    let start = Instant::now();
    let c_sym = SafeGitignoreCache::new_with_env(
        &repo,
        &GlobalGitignoreEnv {
            home: Some(home_sym),
            ..Default::default()
        },
    );
    let c_fifo = SafeGitignoreCache::new_with_env(
        &repo,
        &GlobalGitignoreEnv {
            home: Some(home_fifo),
            ..Default::default()
        },
    );
    let elapsed = start.elapsed();

    // Assert
    assert!(elapsed < Duration::from_secs(2));
    assert!(!c_sym.is_ignored(&target, false));
    assert!(!c_fifo.is_ignored(&target, false));
}

#[test]
fn test_gitignore_pass41_global_regular_gitconfig_excludes_tilde_quotes_and_precedence() {
    use super::{GlobalGitignoreEnv, SafeGitignoreCache};

    // Arrange (Pass 41 #15c)
    let outer = TempDir::new().unwrap();
    let repo = outer.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    init_git_repo(&repo);
    let ignored_secret = repo.join("leak.secret");
    let ignored_tmp = repo.join("cache.tmp");
    let keep_md = repo.join("README.md");

    let home = outer.path().join("home");
    let xdg = outer.path().join("xdg");
    fs::create_dir_all(home.join("my # dir")).unwrap();
    fs::create_dir_all(xdg.join("git")).unwrap();
    fs::write(home.join("my # dir/global_ignore"), "*.secret\n").unwrap();
    fs::write(home.join("xdg_only_ignore"), "*.tmp\n").unwrap();
    fs::write(
        home.join(".gitconfig"),
        concat!(
            "[other]\n",
            "\texcludesFile = ~/xdg_only_ignore\n",
            "[CORE]\n",
            "\texcludesFile = \"~/my # dir/global_ignore\" ; inline comment\n",
        ),
    )
    .unwrap();
    fs::write(
        xdg.join("git/config"),
        "[core]\n\texcludesFile = ~/xdg_only_ignore\n",
    )
    .unwrap();
    let custom_global = outer.path().join("custom.gitconfig");
    fs::write(
        &custom_global,
        "[core] excludesFile = ~/xdg_only_ignore # hash comment\n",
    )
    .unwrap();

    // Act
    let c_home = SafeGitignoreCache::new_with_env(
        &repo,
        &GlobalGitignoreEnv {
            xdg_config_home: Some(xdg.clone()),
            home: Some(home.clone()),
            ..Default::default()
        },
    );
    let c_custom = SafeGitignoreCache::new_with_env(
        &repo,
        &GlobalGitignoreEnv {
            git_config_global: Some(custom_global),
            xdg_config_home: Some(xdg),
            home: Some(home),
            ..Default::default()
        },
    );

    // Assert
    assert!(c_home.is_ignored(&ignored_secret, false));
    assert!(!c_home.is_ignored(&ignored_tmp, false));
    assert!(!c_home.is_ignored(&keep_md, false));
    assert!(c_custom.is_ignored(&ignored_tmp, false));
    assert!(!c_custom.is_ignored(&ignored_secret, false));
}

#[test]
fn test_gitignore_pass41_global_empty_override_and_xdg_default_fallbacks() {
    use super::{GlobalGitignoreEnv, SafeGitignoreCache};

    // Arrange (Pass 41 #15c fallbacks)
    let outer = TempDir::new().unwrap();
    let repo = outer.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    init_git_repo(&repo);
    let ignored_secret = repo.join("leak.secret");
    let ignored_tmp = repo.join("cache.tmp");

    // 1. GIT_CONFIG_GLOBAL="" skips .gitconfig and falls back to $XDG_CONFIG_HOME/git/ignore
    let home = outer.path().join("home");
    let xdg = outer.path().join("xdg");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(xdg.join("git")).unwrap();
    fs::write(home.join("secret_ignore"), "*.secret\n").unwrap();
    fs::write(
        home.join(".gitconfig"),
        "[core]\n\texcludesFile = ~/secret_ignore\n",
    )
    .unwrap();
    fs::write(xdg.join("git/ignore"), "*.tmp\n").unwrap();

    // 2. Default $HOME/.config/git/ignore when XDG_CONFIG_HOME is unset
    let home_default = outer.path().join("home_default");
    fs::create_dir_all(home_default.join(".config/git")).unwrap();
    fs::write(home_default.join(".config/git/ignore"), "*.secret\n").unwrap();

    // 3. XDG git/config takes effect when $HOME/.gitconfig exists without core.excludesFile
    let home_no_excl = outer.path().join("home_no_excl");
    let xdg_override = outer.path().join("xdg_override");
    fs::create_dir_all(&home_no_excl).unwrap();
    fs::create_dir_all(xdg_override.join("git")).unwrap();
    fs::write(home_no_excl.join(".gitconfig"), "[user]\n\tname = Dev\n").unwrap();
    let xdg_excludes = outer.path().join("xdg_excludes");
    fs::write(&xdg_excludes, "*.tmp\n").unwrap();
    let xdg_excludes_cfg = xdg_excludes.display().to_string().replace('\\', "\\\\");
    fs::write(
        xdg_override.join("git/config"),
        format!("[core]\n\texcludesFile = {xdg_excludes_cfg}\n"),
    )
    .unwrap();

    // Act
    let c_empty_global = SafeGitignoreCache::new_with_env(
        &repo,
        &GlobalGitignoreEnv {
            git_config_global: Some(std::path::PathBuf::new()),
            xdg_config_home: Some(xdg),
            home: Some(home),
            ..Default::default()
        },
    );
    let c_default = SafeGitignoreCache::new_with_env(
        &repo,
        &GlobalGitignoreEnv {
            home: Some(home_default),
            ..Default::default()
        },
    );
    let c_xdg = SafeGitignoreCache::new_with_env(
        &repo,
        &GlobalGitignoreEnv {
            xdg_config_home: Some(xdg_override),
            home: Some(home_no_excl),
            ..Default::default()
        },
    );

    // Assert
    assert!(c_empty_global.is_ignored(&ignored_tmp, false));
    assert!(!c_empty_global.is_ignored(&ignored_secret, false));
    assert!(c_default.is_ignored(&ignored_secret, false));
    assert!(!c_default.is_ignored(&ignored_tmp, false));
    assert!(c_xdg.is_ignored(&ignored_tmp, false));
    assert!(!c_xdg.is_ignored(&ignored_secret, false));
}

#[cfg(unix)]
#[test]
fn test_gitignore_pass42_h1_rejects_os_symlink_prefix_plus_in_repo_parent_symlink() {
    // Arrange (Pass 42 #1 / H1): An OS symlink prefix (e.g. macOS `/var -> /private/var`)
    // combined with an in-repo symlink `wt1/esc -> ..` must NEVER allow `gitdir:` to escape
    // `canon_root` via an ancestor check bypass.
    let outer = TempDir::new().unwrap();
    let canon_outer = fs::canonicalize(outer.path()).unwrap();
    let sym_prefix = canon_outer.join("os_sym");
    let real_parent = canon_outer.join("real_parent");
    let wt1 = real_parent.join("wt1");
    let outside_git = real_parent.join("outside_git");
    fs::create_dir_all(&wt1).unwrap();
    fs::create_dir_all(outside_git.join("info")).unwrap();
    fs::create_dir_all(outside_git.join("objects")).unwrap();
    fs::write(outside_git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    fs::write(outside_git.join("info/exclude"), "secret.md\n").unwrap();
    std::os::unix::fs::symlink(&real_parent, &sym_prefix).unwrap();
    std::os::unix::fs::symlink("..", wt1.join("esc")).unwrap();

    // Case 1: canonical `wt1` + `gitdir:` pointing through `os_sym/wt1/esc/outside_git`
    let forged_target = sym_prefix.join("wt1/esc/outside_git");
    fs::write(
        wt1.join(".git"),
        format!("gitdir: {}\n", forged_target.display()),
    )
    .unwrap();
    fs::write(wt1.join("secret.md"), "keep\n").unwrap();

    let wt2 = real_parent.join("wt2");
    fs::create_dir_all(wt2.join("sub")).unwrap();
    std::os::unix::fs::symlink("../..", wt2.join("sub/esc2")).unwrap();
    fs::write(
        wt2.join(".git"),
        format!(
            "gitdir: {}/wt2/sub/esc2/outside_git\n",
            sym_prefix.display()
        ),
    )
    .unwrap();
    fs::write(wt2.join("secret.md"), "keep\n").unwrap();

    // Act & Assert
    assert!(
        list_repo_files_scoped(&wt1, &Config::default(), None)
            .unwrap()
            .contains(&"secret.md".to_owned())
    );
    assert!(
        list_repo_files_scoped(&sym_prefix.join("wt1"), &Config::default(), None)
            .unwrap()
            .contains(&"secret.md".to_owned())
    );
    assert!(
        list_repo_files_scoped(&wt2, &Config::default(), None)
            .unwrap()
            .contains(&"secret.md".to_owned())
    );
}

#[cfg(unix)]
#[test]
fn test_gitignore_pass42_h1_allows_legit_worktree_via_os_symlink_prefix() {
    let outer = TempDir::new().unwrap();
    let canon_outer = fs::canonicalize(outer.path()).unwrap();
    let sym_prefix = canon_outer.join("os_sym");
    let real_parent = canon_outer.join("real_parent");
    let main_repo = real_parent.join("main_repo");
    fs::create_dir_all(&main_repo).unwrap();
    std::os::unix::fs::symlink(&real_parent, &sym_prefix).unwrap();
    init_git_repo(&main_repo);
    fs::write(main_repo.join("init.md"), "init\n").unwrap();
    run_git(&main_repo, &["add", "init.md"]);
    run_git(&main_repo, &["commit", "-m", "init"]);
    fs::write(main_repo.join(".git/info/exclude"), "wt_secret.md\n").unwrap();

    let real_wt = real_parent.join("real_wt");
    run_git(
        &main_repo,
        &["worktree", "add", "-b", "wt-h1", real_wt.to_str().unwrap()],
    );
    fs::write(
        real_wt.join(".git"),
        format!(
            "gitdir: {}/main_repo/.git/worktrees/real_wt\n",
            sym_prefix.display()
        ),
    )
    .unwrap();
    fs::write(
        main_repo.join(".git/worktrees/real_wt/gitdir"),
        format!("{}/real_wt/.git\n", sym_prefix.display()),
    )
    .unwrap();
    fs::write(real_wt.join("wt_secret.md"), "skip\n").unwrap();
    fs::write(real_wt.join("wt_keep.md"), "keep\n").unwrap();

    let files_legit = list_repo_files_scoped(&real_wt, &Config::default(), None).unwrap();
    let files_sym =
        list_repo_files_scoped(&sym_prefix.join("real_wt"), &Config::default(), None).unwrap();
    assert!(!files_legit.contains(&"wt_secret.md".to_owned()));
    assert!(files_legit.contains(&"wt_keep.md".to_owned()));
    assert!(!files_sym.contains(&"wt_secret.md".to_owned()));
    assert!(files_sym.contains(&"wt_keep.md".to_owned()));
}
