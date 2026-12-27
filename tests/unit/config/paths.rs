use std::fs;

use tempfile::TempDir;

use super::*;
use crate::models::IssueKind;

#[test]
fn test_resolve_safe_repo_path_normalizes_and_rejects_escapes() {
    // Arrange
    let outer = TempDir::new().unwrap();
    let repo = outer.path().join("repo");
    fs::create_dir_all(repo.join("src")).unwrap();
    fs::write(repo.join("src/app.py"), "x = 1\n").unwrap();
    let outside = outer.path().join("secret.txt");
    fs::write(&outside, "top-secret\n").unwrap();

    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, repo.join("src/leak.txt")).unwrap();

    // Act
    let (rel, abs) = resolve_safe_repo_path(&repo, "./src/app.py").unwrap();
    let parent_err = resolve_safe_repo_path(&repo, "../secret.txt").unwrap_err();
    let abs_err = resolve_safe_repo_path(&repo, "/etc/passwd").unwrap_err();

    // Assert
    let canon_repo = fs::canonicalize(&repo).unwrap();
    assert_eq!(rel, "src/app.py");
    assert_eq!(abs, canon_repo.join("src/app.py"));
    assert!(matches!(
        parent_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::InvalidTarget,
            ..
        }
    ));
    assert!(matches!(
        abs_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::InvalidTarget,
            ..
        }
    ));

    #[cfg(unix)]
    {
        let sym_err = resolve_safe_repo_path(&repo, "src/leak.txt").unwrap_err();
        assert!(matches!(
            sym_err,
            ClaimLockError::TargetResolution {
                kind: IssueKind::InvalidTarget,
                ..
            }
        ));
    }
}

#[cfg(unix)]
#[test]
fn test_resolve_safe_repo_path_blocks_multihop_broken_symlink_loops_and_allows_in_repo_broken() {
    // Arrange
    let outer = TempDir::new().unwrap();
    let repo = outer.path().join("repo");
    fs::create_dir_all(repo.join("docs")).unwrap();
    let outside_missing = outer.path().join("does_not_exist.txt");

    std::os::unix::fs::symlink(&outside_missing, repo.join("b")).unwrap();
    std::os::unix::fs::symlink("b", repo.join("a")).unwrap();
    std::os::unix::fs::symlink("loop2", repo.join("loop1")).unwrap();
    std::os::unix::fs::symlink("loop1", repo.join("loop2")).unwrap();
    std::os::unix::fs::symlink("../missing.md", repo.join("docs/link.md")).unwrap();

    // Act
    let multihop_err = resolve_safe_repo_path(&repo, "a").unwrap_err();
    let loop_err = resolve_safe_repo_path(&repo, "loop1").unwrap_err();
    let in_repo = resolve_safe_repo_path(&repo, "docs/link.md").unwrap();

    // Assert
    assert!(matches!(
        multihop_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::InvalidTarget,
            ..
        }
    ));
    assert!(matches!(
        loop_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::InvalidTarget,
            ..
        }
    ));
    let canon_repo = fs::canonicalize(&repo).unwrap();
    assert_eq!(
        in_repo,
        ("docs/link.md".to_owned(), canon_repo.join("docs/link.md"))
    );
}

#[test]
fn test_resolve_safe_repo_path_blocks_git_directory_and_absolute_symlink_parent_bypass() {
    // Arrange
    let outer = TempDir::new().unwrap();
    let repo = outer.path().join("repo");
    fs::create_dir_all(repo.join(".git")).unwrap();
    fs::create_dir_all(repo.join("src")).unwrap();
    fs::write(repo.join(".git/config"), "[core]\n").unwrap();
    fs::write(repo.join("src/real.py"), "X = 1\n").unwrap();
    let outside_dir = outer.path().join("outside");
    fs::create_dir_all(&outside_dir).unwrap();
    fs::write(outer.path().join("secret.txt"), "top-secret\n").unwrap();

    let git_err = resolve_safe_repo_path(&repo, ".git/config").unwrap_err();
    assert!(matches!(
        git_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::InvalidTarget,
            ..
        }
    ));

    #[cfg(unix)]
    {
        let canon_repo = fs::canonicalize(&repo).unwrap();
        std::os::unix::fs::symlink(".git/config", repo.join("git_link")).unwrap();
        let git_sym_err = resolve_safe_repo_path(&repo, "git_link").unwrap_err();
        assert!(matches!(
            git_sym_err,
            ClaimLockError::TargetResolution {
                kind: IssueKind::InvalidTarget,
                ..
            }
        ));

        std::os::unix::fs::symlink(&outside_dir, repo.join("esc")).unwrap();
        let crafted = canon_repo.join("esc").join("..").join("secret.txt");
        std::os::unix::fs::symlink(&crafted, repo.join("bypass")).unwrap();
        let bypass_err = resolve_safe_repo_path(&repo, "bypass").unwrap_err();
        assert!(matches!(
            bypass_err,
            ClaimLockError::TargetResolution {
                kind: IssueKind::InvalidTarget,
                ..
            }
        ));

        std::os::unix::fs::symlink("real.py", repo.join("src/alias.py")).unwrap();
        let norm_rel = normalize_cli_path(&repo, &repo, "src/alias.py").unwrap();
        assert_eq!(norm_rel, "src/alias.py");
        let norm_abs =
            normalize_cli_path(&repo, &repo, &repo.join("src/alias.py").to_string_lossy()).unwrap();
        assert_eq!(norm_abs, "src/alias.py");
    }
}

#[cfg(unix)]
#[test]
fn test_verified_dir_cache_still_blocks_escaping_leaf_symlink() {
    // Arrange
    let outer = TempDir::new().unwrap();
    let repo = outer.path().join("repo");
    fs::create_dir_all(repo.join("src/nested")).unwrap();
    fs::write(repo.join("src/nested/app.py"), "X = 1\n").unwrap();
    fs::write(outer.path().join("secret.txt"), "top-secret\n").unwrap();

    let canon_repo = fs::canonicalize(&repo).unwrap();
    let cache = VerifiedDirCache::new();

    // Act: warm dir cache for `src/nested`
    resolve_safe_repo_path_with_cache(&canon_repo, "src/nested/app.py", Some(&cache)).unwrap();
    assert!(cache.contains(&canon_repo.join("src/nested")));

    std::os::unix::fs::symlink(
        outer.path().join("secret.txt"),
        repo.join("src/nested/escape.txt"),
    )
    .unwrap();
    let err = resolve_safe_repo_path_with_cache(&canon_repo, "src/nested/escape.txt", Some(&cache))
        .unwrap_err();
    assert!(matches!(
        err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::InvalidTarget,
            ..
        }
    ));
}

#[test]
fn test_is_git_segment_and_resolve_block_case_and_trailing_variants() {
    // Arrange
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("app.py"), "X = 1\n").unwrap();

    for blocked in [
        ".git", ".GIT", ".Git", ".git.", ".git..", ".git ", ".GIT. .",
    ] {
        assert!(is_git_segment(blocked), "expected blocked: {blocked:?}");
    }
    for allowed in [".gitignore", ".github", "git", "foo.git", ""] {
        assert!(!is_git_segment(allowed), "expected allowed: {allowed:?}");
    }

    for path in [
        ".GIT/config",
        ".git./config",
        ".git /config",
        "sub/.GIT/HEAD",
    ] {
        let err = resolve_safe_repo_path(dir.path(), path).unwrap_err();
        assert!(
            matches!(
                err,
                ClaimLockError::TargetResolution {
                    kind: IssueKind::InvalidTarget,
                    ..
                }
            ),
            "expected InvalidTarget for {path:?}, got {err:?}"
        );
    }

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(".GIT/config", dir.path().join("upper_git_link")).unwrap();
        let err = resolve_safe_repo_path(dir.path(), "upper_git_link").unwrap_err();
        assert!(matches!(
            err,
            ClaimLockError::TargetResolution {
                kind: IssueKind::InvalidTarget,
                ..
            }
        ));
    }
}

#[test]
fn test_is_git_segment_and_safe_segment_block_ntfs_ads_and_non_leading_drive_prefixes() {
    // Arrange
    let outer = TempDir::new().unwrap();
    let repo = outer.path().join("repo");
    fs::create_dir_all(repo.join("a")).unwrap();
    let canon_repo = fs::canonicalize(&repo).unwrap();
    let cache = VerifiedDirCache::new();

    for blocked in [
        ".git::$INDEX_ALLOCATION",
        ".git . :stream",
        ".GIT:secret",
        ".git..:foo",
    ] {
        assert!(is_git_segment(blocked), "expected blocked: {blocked:?}");
    }

    for bad_seg in ["C:", "D:secret.txt", "z:foo", "", ".", "..", "/etc", "a/b"] {
        assert!(
            !is_safe_path_segment(OsStr::new(bad_seg)),
            "expected unsafe segment: {bad_seg:?}"
        );
    }
    assert!(is_safe_path_segment(OsStr::new("normal.rs")));

    for bad_path in [
        ".git::$INDEX_ALLOCATION/config",
        "sub/.git . :stream/HEAD",
        "a/C:/Windows/win.ini",
        "a/D:secret.txt",
    ] {
        let err =
            resolve_safe_repo_path_with_cache(&canon_repo, bad_path, Some(&cache)).unwrap_err();
        assert!(
            matches!(
                err,
                ClaimLockError::TargetResolution {
                    kind: IssueKind::InvalidTarget,
                    ..
                }
            ),
            "expected InvalidTarget for {bad_path:?}, got {err:?}"
        );
    }

    let drive_err = verify_containment_hop_by_hop(
        &canon_repo,
        &["a", "C:", "Windows", "win.ini"],
        "a/C:/Windows/win.ini",
        Some(&cache),
        PathValidationMode::DirectiveTarget,
    )
    .unwrap_err();
    assert!(matches!(
        drive_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::InvalidTarget,
            ..
        }
    ));
    assert!(!cache.contains(Path::new("C:")));
    assert!(!cache.contains(Path::new("C:/Windows")));

    #[cfg(unix)]
    {
        let root_seg = outer.path().to_string_lossy().into_owned();
        let abs_err = verify_containment_hop_by_hop(
            &canon_repo,
            &["a", &root_seg, "outside.txt"],
            "a/abs/outside.txt",
            Some(&cache),
            PathValidationMode::DirectiveTarget,
        )
        .unwrap_err();
        assert!(matches!(
            abs_err,
            ClaimLockError::TargetResolution {
                kind: IssueKind::InvalidTarget,
                ..
            }
        ));
        assert!(!cache.contains(outer.path()));
    }
}

#[test]
fn test_normalize_cli_path_verifies_parent_traversal_and_rejects_git_escape() {
    // Arrange
    let outer = TempDir::new().unwrap();
    let repo = outer.path().join("repo");
    fs::create_dir_all(repo.join(".git")).unwrap();
    fs::create_dir_all(repo.join("docs")).unwrap();
    fs::create_dir_all(repo.join("src")).unwrap();
    fs::write(repo.join("README.md"), "# Readme\n").unwrap();
    fs::write(repo.join("src/foo.rs"), "pub fn foo() {}\n").unwrap();

    for bad in [
        ".git/../src/foo.rs".to_owned(),
        ".git::$INDEX_ALLOCATION/../src/foo.rs".to_owned(),
        repo.join(".git/../src/foo.rs")
            .to_string_lossy()
            .into_owned(),
    ] {
        let err = normalize_cli_path(&repo, &repo, &bad).unwrap_err();
        assert!(
            matches!(
                err,
                ClaimLockError::TargetResolution {
                    kind: IssueKind::InvalidTarget,
                    ..
                }
            ),
            "expected .git traversal rejection for {bad:?}, got {err:?}"
        );
    }

    let docs_cwd = repo.join("docs");
    assert_eq!(
        normalize_cli_path(&repo, &docs_cwd, "../README.md").unwrap(),
        "README.md"
    );
    assert_eq!(normalize_cli_path(&repo, &docs_cwd, "..").unwrap(), "");
    assert_eq!(
        normalize_cli_path(&repo, &repo, "docs/../README.md").unwrap(),
        "README.md"
    );
    assert_eq!(
        normalize_cli_path(
            &repo,
            &repo,
            &repo.join("docs/../README.md").to_string_lossy(),
        )
        .unwrap(),
        "README.md"
    );
    assert_eq!(
        normalize_cli_path(&repo, outer.path(), "repo/docs/../README.md").unwrap(),
        "README.md"
    );
}

#[cfg(unix)]
#[test]
fn test_normalize_cli_path_rejects_symlink_parent_escape_and_preserves_in_repo_symlinks() {
    // Arrange
    let outer = TempDir::new().unwrap();
    let repo = outer.path().join("repo");
    let external_dir = outer.path().join("external");
    fs::create_dir_all(repo.join("docs")).unwrap();
    fs::create_dir_all(repo.join("src")).unwrap();
    fs::create_dir_all(repo.join("a")).unwrap();
    fs::create_dir_all(repo.join("b")).unwrap();
    fs::create_dir_all(&external_dir).unwrap();
    fs::write(repo.join("src/foo.rs"), "pub fn foo() {}\n").unwrap();
    fs::write(repo.join("b/file.rs"), "pub fn b() {}\n").unwrap();
    std::os::unix::fs::symlink(&external_dir, repo.join("escape")).unwrap();
    std::os::unix::fs::symlink("../b", repo.join("a/in_repo_link")).unwrap();

    let docs_cwd = repo.join("docs");
    for (cwd, bad) in [
        (&repo, "escape/../src/foo.rs".to_owned()),
        (
            &repo,
            repo.join("escape/../src/foo.rs")
                .to_string_lossy()
                .into_owned(),
        ),
        (&docs_cwd, "../escape/../src/foo.rs".to_owned()),
        (
            &outer.path().to_path_buf(),
            "repo/escape/../src/foo.rs".to_owned(),
        ),
    ] {
        let err = normalize_cli_path(&repo, cwd, &bad).unwrap_err();
        assert!(
            matches!(
                err,
                ClaimLockError::TargetResolution {
                    kind: IssueKind::InvalidTarget,
                    ..
                }
            ),
            "expected symlink escape rejection for {bad:?}, got {err:?}"
        );
    }

    assert_eq!(
        normalize_cli_path(&repo, &repo, "a/in_repo_link/file.rs").unwrap(),
        "a/in_repo_link/file.rs"
    );
    assert_eq!(
        normalize_cli_path(
            &repo,
            &repo,
            &repo.join("a/in_repo_link/file.rs").to_string_lossy(),
        )
        .unwrap(),
        "a/in_repo_link/file.rs"
    );
}

#[test]
fn test_normalize_cli_path_rejects_windows_drive_relative_paths() {
    // Arrange
    let dir = TempDir::new().unwrap();
    fs::create_dir_all(dir.path().join("src")).unwrap();
    fs::write(dir.path().join("src/app.py"), "X = 1\n").unwrap();

    for bad in ["C:src/app.py", "d:foo.rs", "Z:..\\secret.txt"] {
        let err = normalize_cli_path(dir.path(), dir.path(), bad).unwrap_err();
        assert!(
            matches!(
                err,
                ClaimLockError::TargetResolution {
                    kind: IssueKind::InvalidTarget,
                    ..
                }
            ),
            "expected drive-relative rejection for {bad:?}, got {err:?}"
        );
    }
}

#[test]
fn test_normalize_windows_device_prefix_handles_verbatim_nt_and_unc() {
    assert_eq!(
        normalize_windows_device_prefix(Path::new(r"\\?\C:\repo\src\a.rs")),
        PathBuf::from(r"C:\repo\src\a.rs")
    );
    assert_eq!(
        normalize_windows_device_prefix(Path::new(r"\??\C:\repo\src\a.rs")),
        PathBuf::from(r"C:\repo\src\a.rs")
    );
    assert_eq!(
        normalize_windows_device_prefix(Path::new(r"\\?\UNC\server\share\repo")),
        PathBuf::from(r"\\server\share\repo")
    );
    assert_eq!(
        normalize_windows_device_prefix(Path::new(r"\??\unc\server\share\repo")),
        PathBuf::from(r"\\server\share\repo")
    );
    assert_eq!(
        normalize_windows_device_prefix(Path::new(r"\??\Volume{1234}\repo")),
        PathBuf::from(r"\\?\Volume{1234}\repo")
    );
    assert_eq!(
        normalize_windows_device_prefix(Path::new(r"\\?\Я\foo")),
        PathBuf::from(r"\\?\Я\foo")
    );
}

#[cfg(unix)]
#[test]
fn test_expand_symlink_hop_handles_ancestor_symlink_alias_without_folding_parent_escape() {
    // Arrange
    let outer = TempDir::new().unwrap();
    let real_parent = outer.path().join("real_parent");
    let alias_parent = outer.path().join("alias_parent");
    let repo = real_parent.join("repo");
    let outside = outer.path().join("outside");
    fs::create_dir_all(repo.join("src")).unwrap();
    fs::create_dir_all(&outside).unwrap();
    fs::write(repo.join("src/real.py"), "X = 1\n").unwrap();
    fs::write(outer.path().join("secret.txt"), "top-secret\n").unwrap();
    std::os::unix::fs::symlink(&real_parent, &alias_parent).unwrap();

    let aliased_target = alias_parent.join("repo/src/real.py");
    std::os::unix::fs::symlink(&aliased_target, repo.join("src/via_alias.py")).unwrap();

    std::os::unix::fs::symlink(&outside, repo.join("esc")).unwrap();
    let crafted = alias_parent.join("repo/esc/../secret.txt");
    std::os::unix::fs::symlink(&crafted, repo.join("alias_bypass")).unwrap();

    let dotdot = alias_parent.join("repo/../outside");
    std::os::unix::fs::symlink(&dotdot, repo.join("alias_dotdot")).unwrap();

    // Act
    let ok = resolve_safe_repo_path(&repo, "src/via_alias.py").unwrap();
    let bypass_err = resolve_safe_repo_path(&repo, "alias_bypass").unwrap_err();
    let dotdot_err = resolve_safe_repo_path(&repo, "alias_dotdot").unwrap_err();

    // Assert
    let canon_repo = fs::canonicalize(&repo).unwrap();
    assert_eq!(
        ok,
        (
            "src/via_alias.py".to_owned(),
            canon_repo.join("src/via_alias.py")
        )
    );
    assert!(matches!(
        bypass_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::InvalidTarget,
            ..
        }
    ));
    assert!(matches!(
        dotdot_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::InvalidTarget,
            ..
        }
    ));
}

#[test]
fn test_resolve_safe_repo_path_with_meta_and_sharded_cache() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let canon = fs::canonicalize(dir.path()).unwrap();
    let cache = VerifiedDirCache::new();
    for i in 0..32 {
        let sub = dir.path().join(format!("pkg_{i:02}"));
        fs::create_dir_all(&sub).unwrap();
        fs::write(sub.join("mod.rs"), "pub fn ok() {}\n").unwrap();
    }

    for i in 0..32 {
        let rel = format!("pkg_{i:02}/mod.rs");
        let (norm, joined, meta) =
            resolve_safe_repo_path_with_meta(&canon, &rel, Some(&cache)).unwrap();
        assert_eq!(norm, rel);
        assert_eq!(joined, canon.join(format!("pkg_{i:02}")).join("mod.rs"));
        assert!(meta.is_some_and(|m| m.is_file()));
        assert!(cache.contains(&canon.join(format!("pkg_{i:02}"))));
    }

    let (_, _, missing_meta) =
        resolve_safe_repo_path_with_meta(&canon, "pkg_00/missing.rs", Some(&cache)).unwrap();
    assert!(missing_meta.is_none());

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("mod.rs", dir.path().join("pkg_00/link.rs")).unwrap();
        let (_, _, sym_meta) =
            resolve_safe_repo_path_with_meta(&canon, "pkg_00/link.rs", Some(&cache)).unwrap();
        assert!(sym_meta.is_none());
    }

    cache.clear();
    assert!(!cache.contains(&canon.join("pkg_00")));
    assert!(!cache.contains(&canon.join("pkg_31")));
}

#[test]
fn test_windows_forbidden_segment_chars_and_joined_uses_canonical_root() {
    // Arrange & Assert
    for forbidden in [
        "esc.",
        "file.",
        "file..",
        "dir ",
        "dir  ",
        "esc. ",
        "esc .",
        "foo:bar",
        "file.txt:$DATA",
        ":",
    ] {
        assert!(
            has_windows_forbidden_segment_chars(forbidden.as_bytes()),
            "expected forbidden Windows segment: {forbidden:?}"
        );
    }
    for allowed in [
        "normal.rs",
        ".gitignore",
        "my file.md",
        "v1.2.3",
        "esc",
        ".hidden",
    ] {
        assert!(
            !has_windows_forbidden_segment_chars(allowed.as_bytes()),
            "expected allowed Windows segment: {allowed:?}"
        );
    }

    #[cfg(windows)]
    {
        for bad in ["esc.", "dir ", "foo:bar"] {
            assert!(
                !is_safe_path_segment(OsStr::new(bad)),
                "expected Windows segment rejection: {bad:?}"
            );
        }
    }

    let outer = TempDir::new().unwrap();
    let real_parent = outer.path().join("real_parent");
    let repo = real_parent.join("repo");
    fs::create_dir_all(repo.join("src")).unwrap();
    fs::write(repo.join("src/app.py"), "X = 1\n").unwrap();
    let canon_repo = fs::canonicalize(&repo).unwrap();

    let (rel, joined) = resolve_safe_repo_path(&repo, "src/app.py").unwrap();
    let (rel_meta, joined_meta, meta) =
        resolve_safe_repo_path_with_meta(&canon_repo, "src/app.py", None).unwrap();

    assert_eq!(rel, "src/app.py");
    assert_eq!(rel_meta, "src/app.py");
    assert!(joined.starts_with(&canon_repo));
    assert_eq!(joined, canon_repo.join("src/app.py"));
    assert!(joined_meta.starts_with(&canon_repo));
    assert_eq!(joined_meta, canon_repo.join("src/app.py"));
    assert!(meta.is_some_and(|m| m.is_file()));

    #[cfg(unix)]
    {
        let alias_parent = outer.path().join("alias_parent");
        std::os::unix::fs::symlink(&real_parent, &alias_parent).unwrap();
        let alias_repo = alias_parent.join("repo");

        let (alias_rel, alias_joined) = resolve_safe_repo_path(&alias_repo, "src/app.py").unwrap();
        assert_eq!(alias_rel, "src/app.py");
        assert!(alias_joined.starts_with(&canon_repo));
        assert_eq!(alias_joined, canon_repo.join("src/app.py"));
        assert_ne!(alias_joined, alias_repo.join("src/app.py"));
    }
}

#[test]
fn test_resolve_safe_repo_path_rejects_oversized_paths_fast_with_empty_and_warm_cache() {
    use std::time::{Duration, Instant};

    // Arrange
    let dir = TempDir::new().unwrap();
    fs::create_dir_all(dir.path().join("a/b")).unwrap();
    fs::write(dir.path().join("a/b/c.rs"), "pub fn ok() {}\n").unwrap();
    let canon = fs::canonicalize(dir.path()).unwrap();

    let empty_cache = VerifiedDirCache::new();
    let warm_cache = VerifiedDirCache::new();
    resolve_safe_repo_path_with_cache(&canon, "a/b/c.rs", Some(&warm_cache)).unwrap();
    assert_eq!(warm_cache.max_depth(), 2);

    let deep_40k = format!("{}b", "a/".repeat(39_999));
    let over_segs = format!("{}b", "a/".repeat(MAX_TARGET_PATH_SEGMENTS));
    let over_bytes = "a".repeat(MAX_TARGET_PATH_BYTES + 1);
    let exact_segs = format!("{}b", "a/".repeat(MAX_TARGET_PATH_SEGMENTS - 1));

    // Act
    let t_empty = Instant::now();
    let empty_err =
        resolve_safe_repo_path_with_cache(&canon, &deep_40k, Some(&empty_cache)).unwrap_err();
    let empty_elapsed = t_empty.elapsed();

    let t_warm = Instant::now();
    let warm_err =
        resolve_safe_repo_path_with_cache(&canon, &deep_40k, Some(&warm_cache)).unwrap_err();
    let warm_elapsed = t_warm.elapsed();

    let over_segs_err =
        resolve_safe_repo_path_with_cache(&canon, &over_segs, Some(&warm_cache)).unwrap_err();
    let over_bytes_err =
        resolve_safe_repo_path_with_cache(&canon, &over_bytes, Some(&warm_cache)).unwrap_err();
    let (exact_rel, _) =
        resolve_safe_repo_path_with_cache(&canon, &exact_segs, Some(&warm_cache)).unwrap();

    // Assert
    assert!(matches!(
        empty_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::InvalidTarget,
            ..
        }
    ));
    assert!(
        empty_elapsed < Duration::from_millis(50),
        "40k-segment path with empty cache took {empty_elapsed:?}"
    );
    assert!(matches!(
        warm_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::InvalidTarget,
            ..
        }
    ));
    assert!(
        warm_elapsed < Duration::from_millis(50),
        "40k-segment path with warm cache took {warm_elapsed:?}"
    );
    assert!(matches!(
        over_segs_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::InvalidTarget,
            ref detail,
            ..
        } if detail.contains("maximum of 256 segments")
    ));
    assert!(matches!(
        over_bytes_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::InvalidTarget,
            ref detail,
            ..
        } if detail.contains("maximum of 4096 bytes")
    ));
    assert_eq!(exact_rel, exact_segs);
}

#[test]
fn test_find_cached_dir_prefix_bounds_probe_by_max_cached_depth_and_resets_on_clear() {
    use std::time::{Duration, Instant};

    // Arrange
    let dir = TempDir::new().unwrap();
    fs::create_dir_all(dir.path().join("a/b")).unwrap();
    fs::write(dir.path().join("a/b/leaf.rs"), "pub fn ok() {}\n").unwrap();
    let canon = fs::canonicalize(dir.path()).unwrap();
    let cache = VerifiedDirCache::new();

    let mut parts = vec!["a"; 20_000];
    parts[1] = "b";
    parts[19_999] = "leaf.rs";
    let miss_parts = vec!["z"; 20_000];

    assert_eq!(cache.max_depth(), 0);
    let t_empty = Instant::now();
    let empty_hit = find_cached_dir_prefix(
        &canon,
        &parts,
        Some(&cache),
        PathValidationMode::DirectiveTarget,
    );
    let empty_elapsed = t_empty.elapsed();
    assert_eq!(empty_hit, (canon.clone(), 0));
    assert!(
        empty_elapsed < Duration::from_millis(50),
        "empty-cache prefix probe on 20k segments took {empty_elapsed:?}"
    );

    resolve_safe_repo_path_with_cache(&canon, "a/b/leaf.rs", Some(&cache)).unwrap();
    assert_eq!(cache.max_depth(), 2);
    assert!(cache.contains(&canon.join("a")));
    assert!(cache.contains(&canon.join("a/b")));

    let t_hit = Instant::now();
    let warm_hit = find_cached_dir_prefix(
        &canon,
        &parts,
        Some(&cache),
        PathValidationMode::DirectiveTarget,
    );
    let hit_elapsed = t_hit.elapsed();
    assert_eq!(warm_hit, (canon.join("a/b"), 2));
    assert!(
        hit_elapsed < Duration::from_millis(50),
        "warm-cache hit on 20k segments took {hit_elapsed:?}"
    );

    let t_miss = Instant::now();
    let warm_miss = find_cached_dir_prefix(
        &canon,
        &miss_parts,
        Some(&cache),
        PathValidationMode::DirectiveTarget,
    );
    let miss_elapsed = t_miss.elapsed();
    assert_eq!(warm_miss, (canon.clone(), 0));
    assert!(
        miss_elapsed < Duration::from_millis(50),
        "warm-cache miss on 20k segments took {miss_elapsed:?}"
    );

    cache.clear();
    assert_eq!(cache.max_depth(), 0);
    assert!(!cache.contains(&canon.join("a/b")));
    assert_eq!(
        find_cached_dir_prefix(
            &canon,
            &parts,
            Some(&cache),
            PathValidationMode::DirectiveTarget
        ),
        (canon, 0)
    );
}

#[test]
fn test_resolve_and_normalize_preserve_leading_and_trailing_whitespace_filenames() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let canon = fs::canonicalize(dir.path()).unwrap();
    fs::write(dir.path().join(" a.txt"), "spaced\n").unwrap();
    fs::write(dir.path().join("a.txt"), "plain\n").unwrap();

    // Act
    let (rel_lead, abs_lead) = resolve_safe_repo_path(dir.path(), " a.txt").unwrap();
    let cli_lead = normalize_cli_path(dir.path(), dir.path(), " a.txt").unwrap();
    let empty_err = resolve_safe_repo_path(dir.path(), "").unwrap_err();
    let git_space_err = resolve_safe_repo_path(dir.path(), ".git /config").unwrap_err();

    // Assert
    assert_eq!(rel_lead, " a.txt");
    assert_eq!(abs_lead, canon.join(" a.txt"));
    assert_eq!(cli_lead, " a.txt");
    assert!(matches!(
        empty_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::InvalidTarget,
            ..
        }
    ));
    assert!(matches!(
        git_space_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::InvalidTarget,
            ..
        }
    ));

    #[cfg(unix)]
    {
        fs::write(dir.path().join("b.txt "), "trailing\n").unwrap();
        let (rel_trail, abs_trail) = resolve_safe_repo_path(dir.path(), "b.txt ").unwrap();
        let cli_trail = normalize_cli_path(dir.path(), dir.path(), "b.txt ").unwrap();
        assert_eq!(rel_trail, "b.txt ");
        assert_eq!(abs_trail, canon.join("b.txt "));
        assert_eq!(cli_trail, "b.txt ");
    }
}

#[cfg(unix)]
#[test]
fn test_path_to_posix_rejects_non_utf8_and_walked_resolver_preserves_unix_filenames() {
    use std::os::unix::ffi::OsStrExt;

    // Arrange: non-UTF-8 path, Unix colon filename, Unix literal backslash filename, and >256-deep path
    let bad = Path::new(OsStr::from_bytes(b"dir/\xffbad.md"));
    assert_eq!(path_to_posix(bad), None);

    let dir = TempDir::new().unwrap();
    let canon = fs::canonicalize(dir.path()).unwrap();
    fs::write(dir.path().join("a:b.txt"), "colon\n").unwrap();
    fs::write(dir.path().join(r"a\b.md"), "backslash\n").unwrap();
    fs::create_dir_all(dir.path().join("a")).unwrap();
    fs::write(dir.path().join("a/b.md"), "slash\n").unwrap();

    let mut deep_rel = String::new();
    let mut deep_dir = dir.path().to_path_buf();
    for _ in 0..260 {
        deep_dir.push("d");
        deep_rel.push_str("d/");
    }
    fs::create_dir_all(&deep_dir).unwrap();
    fs::write(deep_dir.join("leaf.txt"), "deep\n").unwrap();
    deep_rel.push_str("leaf.txt");

    let cache = VerifiedDirCache::new();

    // Act
    let (colon_rel, colon_abs, colon_meta) =
        resolve_walked_repo_path_with_meta(&canon, "a:b.txt", Some(&cache)).unwrap();
    let (bs_rel, bs_abs, bs_meta) =
        resolve_walked_repo_path_with_meta(&canon, r"a\b.md", Some(&cache)).unwrap();
    let (deep_norm, deep_abs, deep_meta) =
        resolve_walked_repo_path_with_meta(&canon, &deep_rel, Some(&cache)).unwrap();
    let escape_err =
        resolve_walked_repo_path_with_meta(&canon, "../escape.md", Some(&cache)).unwrap_err();
    let git_err =
        resolve_walked_repo_path_with_meta(&canon, ".git/config", Some(&cache)).unwrap_err();

    // Assert
    assert_eq!(colon_rel, "a:b.txt");
    assert_eq!(colon_abs, canon.join("a:b.txt"));
    assert!(colon_meta.is_some_and(|m| m.is_file()));

    assert_eq!(bs_rel, r"a\b.md");
    assert_eq!(bs_abs, canon.join(r"a\b.md"));
    assert_ne!(bs_abs, canon.join("a/b.md"));
    assert!(bs_meta.is_some_and(|m| m.is_file()));

    assert_eq!(deep_norm, deep_rel);
    assert_eq!(deep_abs, canon.join(&deep_rel));
    assert!(deep_meta.is_some_and(|m| m.is_file()));

    assert!(matches!(
        escape_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::InvalidTarget,
            ..
        }
    ));
    assert!(matches!(
        git_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::InvalidTarget,
            ..
        }
    ));
}

#[cfg(target_os = "macos")]
#[test]
fn test_macos_paths_normalize_nfd_to_nfc_consistently() {
    // Arrange: create an NFD-encoded filename (`cafe\u{0301}.md`) on APFS
    let dir = TempDir::new().unwrap();
    let canon = fs::canonicalize(dir.path()).unwrap();
    let nfd = "cafe\u{0301}.md";
    let nfc = "caf\u{00e9}.md";
    fs::write(dir.path().join(nfd), "hello\n").unwrap();

    // Act
    let posix = path_to_posix(Path::new(nfd)).unwrap();
    let (safe_rel, _, safe_meta) = resolve_safe_repo_path_with_meta(&canon, nfd, None).unwrap();
    let (walk_rel, _, walk_meta) = resolve_walked_repo_path_with_meta(&canon, nfd, None).unwrap();

    // Assert: all paths canonicalize to NFC and still open the file on APFS
    assert_eq!(posix, nfc);
    assert_eq!(safe_rel, nfc);
    assert_eq!(walk_rel, nfc);
    assert!(safe_meta.is_some_and(|m| m.is_file()));
    assert!(walk_meta.is_some_and(|m| m.is_file()));
}

#[cfg(unix)]
#[test]
fn test_resolve_directive_target_memoizes_symlink_chains_and_caps_expansion_steps() {
    use std::time::{Duration, Instant};

    // Arrange: 35-hop in-repo symlink chain `s0 -> x/../x/../s1 ... -> target.py`
    let dir = TempDir::new().unwrap();
    let canon = fs::canonicalize(dir.path()).unwrap();
    fs::create_dir_all(dir.path().join("x")).unwrap();
    fs::write(dir.path().join("target.py"), "X = 1\n").unwrap();
    for i in 0..35usize {
        let next = if i == 34 {
            "target.py".to_owned()
        } else {
            format!("s{}", i + 1)
        };
        let target = format!("{}{next}", "x/../".repeat(20));
        std::os::unix::fs::symlink(target, dir.path().join(format!("s{i}"))).unwrap();
    }
    let cache = VerifiedDirCache::new();

    // Act: resolve `s0` 10,000 times with shared scan cache
    let start = Instant::now();
    for _ in 0..10_000usize {
        let (rel, _) = resolve_directive_target_with_cache(&canon, "s0", Some(&cache)).unwrap();
        assert_eq!(rel, "s0");
    }
    let elapsed = start.elapsed();

    // Arrange 2: single 35-hop bomb exceeding MAX_CONTAINMENT_STEPS (35 * 300 > 8192)
    for i in 0..35usize {
        let next = if i == 34 {
            "target.py".to_owned()
        } else {
            format!("b{}", i + 1)
        };
        let target = format!("{}{next}", "x/../".repeat(150));
        std::os::unix::fs::symlink(target, dir.path().join(format!("b{i}"))).unwrap();
    }
    let bomb_err = resolve_directive_target_with_cache(&canon, "b0", Some(&cache)).unwrap_err();

    // Assert
    assert!(
        elapsed < Duration::from_millis(500),
        "10k symlink-chain directive resolutions took too long: {elapsed:?}"
    );
    assert!(matches!(
        bomb_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::InvalidTarget,
            ref detail,
            ..
        } if detail.contains("containment steps")
    ));
}
