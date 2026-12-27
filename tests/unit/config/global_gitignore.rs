#[cfg(unix)]
use std::fs;
use std::path::PathBuf;

#[cfg(unix)]
use tempfile::TempDir;

use super::*;
#[cfg(unix)]
use crate::config::gitignore::SafeGitignoreCache;
#[cfg(unix)]
use crate::test_support::init_git_repo;

#[cfg(unix)]
#[test]
fn test_global_gitignore_pass42_m1_null_device_overrides_fall_back_cleanly() {
    // Arrange (Pass 42 #22 / M1): GIT_CONFIG_GLOBAL=/dev/null and GIT_CONFIG_SYSTEM=/dev/null
    // must not abort config lookup, so lower-precedence config and $XDG_CONFIG_HOME/git/ignore apply.
    let outer = TempDir::new().unwrap();
    let repo = outer.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    init_git_repo(&repo);
    let xdg_ignored = repo.join("cache.tmp");
    let sys_ignored = repo.join("sys.bak");
    let home_ignored = repo.join("home.secret");
    fs::write(&xdg_ignored, "tmp\n").unwrap();
    fs::write(&sys_ignored, "bak\n").unwrap();
    fs::write(&home_ignored, "sec\n").unwrap();

    let home = outer.path().join("home");
    let xdg = outer.path().join("xdg");
    fs::create_dir_all(xdg.join("git")).unwrap();
    fs::create_dir_all(&home).unwrap();
    fs::write(home.join("home_ignore"), "*.secret\n").unwrap();
    fs::write(
        home.join(".gitconfig"),
        "[core]\n\texcludesFile = ~/home_ignore\n",
    )
    .unwrap();
    fs::write(xdg.join("git/ignore"), "*.tmp\n").unwrap();

    let sys_cfg = outer.path().join("system.gitconfig");
    let sys_excludes = outer.path().join("sys_ignore");
    fs::write(&sys_excludes, "*.bak\n").unwrap();
    fs::write(
        &sys_cfg,
        format!("[core]\n\texcludesFile = {}\n", sys_excludes.display()),
    )
    .unwrap();

    // Case 1: both global and system are /dev/null -> falls back to $XDG_CONFIG_HOME/git/ignore
    // (and skips $HOME/.gitconfig because GIT_CONFIG_GLOBAL is explicitly set).
    let both_null = SafeGitignoreCache::new_with_env(
        &repo,
        &GlobalGitignoreEnv {
            git_config_global: Some(PathBuf::from("/dev/null")),
            xdg_config_home: Some(xdg.clone()),
            home: Some(home.clone()),
            git_config_system: Some(PathBuf::from("/dev/null")),
            git_config_nosystem: false,
        },
    );
    assert!(both_null.is_ignored(&xdg_ignored, false));
    assert!(!both_null.is_ignored(&home_ignored, false));
    assert!(!both_null.is_ignored(&sys_ignored, false));

    // Case 2: GIT_CONFIG_GLOBAL=/dev/null allows GIT_CONFIG_SYSTEM to take effect.
    let global_null_sys_set = SafeGitignoreCache::new_with_env(
        &repo,
        &GlobalGitignoreEnv {
            git_config_global: Some(PathBuf::from("/dev/null")),
            xdg_config_home: Some(xdg.clone()),
            home: Some(home.clone()),
            git_config_system: Some(sys_cfg),
            git_config_nosystem: false,
        },
    );
    assert!(global_null_sys_set.is_ignored(&sys_ignored, false));
    assert!(!global_null_sys_set.is_ignored(&xdg_ignored, false));

    // Case 3: GIT_CONFIG_SYSTEM=/dev/null still falls back to $XDG_CONFIG_HOME/git/ignore when
    // user gitconfig does not specify core.excludesFile.
    let empty_global = outer.path().join("empty.gitconfig");
    fs::write(&empty_global, "[user]\n\tname = Dev\n").unwrap();
    let sys_null = SafeGitignoreCache::new_with_env(
        &repo,
        &GlobalGitignoreEnv {
            git_config_global: Some(empty_global),
            xdg_config_home: Some(xdg),
            home: Some(home),
            git_config_system: Some(PathBuf::from("/dev/null")),
            git_config_nosystem: false,
        },
    );
    assert!(sys_null.is_ignored(&xdg_ignored, false));
}

#[test]
fn test_global_gitignore_pass42_m2_line_continuations_and_spoof_resistance() {
    // Arrange & Act & Assert (Pass 42 #23 / M2)
    // 1. Unquoted line continuation (LF and CRLF)
    assert_eq!(
        parse_core_excludes_file("[core]\n excludesFile = /path/\\\nsys_ignore\n", None),
        ExcludesConfigDecision::Set(PathBuf::from("/path/sys_ignore"))
    );
    assert_eq!(
        parse_core_excludes_file("[core]\r\n excludesFile = /path/\\\r\nsys_ignore\r\n", None),
        ExcludesConfigDecision::Set(PathBuf::from("/path/sys_ignore"))
    );

    // 2. Quoted line continuation preserving `#` and `;` inside quotes across lines
    assert_eq!(
        parse_core_excludes_file(
            "[core]\n excludesFile = \"/path/\\\n#not_comment/\\\n;also_ok/\\\nsys_ignore\"\n",
            None
        ),
        ExcludesConfigDecision::Set(PathBuf::from("/path/#not_comment/;also_ok/sys_ignore"))
    );

    // 3. Escaped trailing `\\` is NOT a line continuation
    assert_eq!(
        parse_core_excludes_file(
            "[core]\n excludesFile = /path/\\\\\n[other]\n excludesFile = /other\n",
            None
        ),
        ExcludesConfigDecision::Set(PathBuf::from("/path/\\"))
    );

    // 4. Triple trailing `\\\` = literal `\` + line continuation
    assert_eq!(
        parse_core_excludes_file("[core]\n excludesFile = /path/\\\\\\\nsys_ignore\n", None),
        ExcludesConfigDecision::Set(PathBuf::from("/path/\\sys_ignore"))
    );

    // 5. [alias] value ending in `\` swallows `[core]` line and MUST NOT switch `in_core = true`
    assert_eq!(
        parse_core_excludes_file(
            "[alias]\n x = hello\\\n[core]\n excludesFile = /spoofed\n",
            None
        ),
        ExcludesConfigDecision::Unset
    );
    assert_eq!(
        parse_core_excludes_file(
            "[alias]\n x = \"hello\\\n[core]\"\n excludesFile = /spoofed\n",
            None
        ),
        ExcludesConfigDecision::Unset
    );

    // 6. Trailing `\` inside unquoted `#` or `;` comment is NOT a line continuation
    assert_eq!(
        parse_core_excludes_file(
            "[alias]\n x = \"hello\" # comment \\\n[core]\n excludesFile = /real\n",
            None
        ),
        ExcludesConfigDecision::Set(PathBuf::from("/real"))
    );
    assert_eq!(
        parse_core_excludes_file("[core]\n ; comment \\\n excludesFile = /after_semi\n", None),
        ExcludesConfigDecision::Set(PathBuf::from("/after_semi"))
    );

    // 7. Section headers and keys themselves cannot span lines via `\`
    assert_eq!(
        parse_core_excludes_file("[co\\\nre]\n excludesFile = /bad\n", None),
        ExcludesConfigDecision::Unset
    );
    assert_eq!(
        parse_core_excludes_file("[core]\n excludes\\\nFile = /bad\n", None),
        ExcludesConfigDecision::Unset
    );
}

#[cfg(unix)]
#[test]
fn test_global_gitignore_pass42_m3_relative_excludes_resolved_against_git_root_no_symlink() {
    // Arrange (Pass 42 #24 / M3): relative `core.excludesFile` resolves against `git_root`
    // (not process CWD) and rejects symlink / `..` symlink escapes cleanly.
    let outer = TempDir::new().unwrap();
    let repo = outer.path().join("repo");
    let sub = repo.join("sub");
    fs::create_dir_all(&sub).unwrap();
    init_git_repo(&repo);

    fs::write(repo.join(".repo_global_ignore"), "*.secret\n").unwrap();
    fs::write(sub.join("sub.ignore"), "*.subsec\n").unwrap();
    fs::write(repo.join("leak.secret"), "skip\n").unwrap();
    fs::write(repo.join("sub/leak.subsec"), "skip\n").unwrap();
    fs::write(repo.join("keep.txt"), "keep\n").unwrap();

    let outside = outer.path().join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("outside.ignore"), "*.txt\n").unwrap();
    std::os::unix::fs::symlink(&outside, repo.join("sym_dir")).unwrap();
    std::os::unix::fs::symlink(outside.join("outside.ignore"), repo.join("sym.ignore")).unwrap();

    let cfg_root_rel = outer.path().join("cfg_root_rel");
    fs::write(
        &cfg_root_rel,
        "[core]\n\texcludesFile = .repo_global_ignore\n",
    )
    .unwrap();

    let cfg_sub_rel = outer.path().join("cfg_sub_rel");
    fs::write(&cfg_sub_rel, "[core]\n\texcludesFile = sub/sub.ignore\n").unwrap();

    let cfg_sym_escape = outer.path().join("cfg_sym_escape");
    fs::write(
        &cfg_sym_escape,
        "[core]\n\texcludesFile = sym_dir/../outside/outside.ignore\n",
    )
    .unwrap();

    let cfg_sym_file = outer.path().join("cfg_sym_file");
    fs::write(&cfg_sym_file, "[core]\n\texcludesFile = sym.ignore\n").unwrap();

    // Act: walk from `sub` (not repo root), and test symlink escapes
    let c_from_sub = SafeGitignoreCache::new_with_env(
        &sub,
        &GlobalGitignoreEnv {
            git_config_global: Some(cfg_root_rel),
            git_config_nosystem: true,
            ..Default::default()
        },
    );
    let c_nested_rel = SafeGitignoreCache::new_with_env(
        &repo,
        &GlobalGitignoreEnv {
            git_config_global: Some(cfg_sub_rel),
            git_config_nosystem: true,
            ..Default::default()
        },
    );
    let c_sym_escape = SafeGitignoreCache::new_with_env(
        &repo,
        &GlobalGitignoreEnv {
            git_config_global: Some(cfg_sym_escape),
            git_config_nosystem: true,
            ..Default::default()
        },
    );
    let c_sym_file = SafeGitignoreCache::new_with_env(
        &repo,
        &GlobalGitignoreEnv {
            git_config_global: Some(cfg_sym_file),
            git_config_nosystem: true,
            ..Default::default()
        },
    );

    // Assert
    assert!(c_from_sub.is_ignored(&repo.join("leak.secret"), false));
    assert!(!c_from_sub.is_ignored(&repo.join("keep.txt"), false));
    assert!(c_nested_rel.is_ignored(&repo.join("sub/leak.subsec"), false));
    assert!(!c_sym_escape.is_ignored(&repo.join("keep.txt"), false));
    assert!(!c_sym_file.is_ignored(&repo.join("keep.txt"), false));
}
