use std::fs;
use std::time::{Duration, Instant};

use tempfile::TempDir;

use super::*;
use crate::config::resolve_directive_target_with_cache;
#[cfg(unix)]
use crate::config::{normalize_cli_path, resolve_target_for_extraction_with_cache};
#[cfg(unix)]
use crate::extractors::ExtractorRegistry;
use crate::models::IssueKind;
#[cfg(unix)]
use crate::models::SliceKind;

#[cfg(unix)]
#[test]
fn test_extraction_resolves_deep_symlink_chain_and_blocks_missing_dotdot_traversal() {
    // Arrange: 35-hop in-repo symlink chain (exceeds macOS MAXSYMLINKS=32 but within MAX_SYMLINK_HOPS=40)
    // plus a broken `missing/../real.py` symlink that POSIX treats as ENOENT.
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("real.py"), "X = 42\n").unwrap();
    let mut prev = "real.py".to_owned();
    for i in (0..35).rev() {
        let name = format!("s{i}.py");
        std::os::unix::fs::symlink(&prev, dir.path().join(&name)).unwrap();
        prev = name;
    }
    std::os::unix::fs::symlink("missing/../real.py", dir.path().join("broken_dotdot.py")).unwrap();

    let canon = fs::canonicalize(dir.path()).unwrap();
    let mut ext = ExtractorRegistry::new();

    // Act
    let target = resolve_target_for_extraction_with_cache(&canon, "s0.py", None).unwrap();
    let ev = ext
        .extract(dir.path(), "s0.py", Some("X"), SliceKind::Value)
        .unwrap();
    let broken_target =
        resolve_target_for_extraction_with_cache(&canon, "broken_dotdot.py", None).unwrap();
    let broken_err = ext
        .extract(dir.path(), "broken_dotdot.py", Some("X"), SliceKind::Value)
        .unwrap_err();

    // Assert
    assert_eq!(target.resolved_path, canon.join("real.py"));
    assert!(!target.broken_traversal);
    assert_eq!(ev.canonical, "42");
    assert!(broken_target.broken_traversal);
    assert!(matches!(
        broken_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ..
        }
    ));
}

#[cfg(unix)]
#[test]
fn test_prefix_and_normalized_directive_caches_eliminate_symlink_chain_re_walks() {
    // Arrange: 38-hop symlink chain `d0 -> ... -> real_dir` with 1,500 distinct leaves + varied `./\` spellings
    let dir = TempDir::new().unwrap();
    fs::create_dir_all(dir.path().join("real_dir")).unwrap();
    let mut prev = "real_dir".to_owned();
    for i in (0..38).rev() {
        let name = format!("d{i}");
        std::os::unix::fs::symlink(&prev, dir.path().join(&name)).unwrap();
        prev = name;
    }
    let canon = fs::canonicalize(dir.path()).unwrap();
    let cache = VerifiedDirCache::new();

    // Act
    let start = Instant::now();
    for i in 0..1_500 {
        let varied = format!("{}/d0/f{i}.py", "./".repeat((i % 5) + 1));
        let (rel, _) = resolve_directive_target_with_cache(&canon, &varied, Some(&cache)).unwrap();
        assert_eq!(rel, format!("d0/f{i}.py"));
    }
    // Syntactic oversized rejections must not pollute cache
    let huge = "a".repeat(10_000);
    let err = resolve_directive_target_with_cache(&canon, &huge, Some(&cache)).unwrap_err();
    let elapsed = start.elapsed();

    // Assert
    assert!(matches!(
        err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::InvalidTarget,
            ref target,
            ..
        } if target.len() <= 520
    ));
    assert!(
        elapsed < Duration::from_secs(10),
        "1,500 symlinked prefix resolutions took {elapsed:?}"
    );
}

#[cfg(unix)]
#[test]
fn test_normalize_cli_path_preserves_unix_backslash_and_leading_backslash_filenames() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let lead_name = String::from(r"\lead.md");
    fs::write(dir.path().join(r"d\x.md"), "doc\n").unwrap();
    fs::write(dir.path().join(&lead_name), "doc\n").unwrap();

    // Act & Assert
    assert_eq!(
        normalize_cli_path(dir.path(), dir.path(), r"d\x.md").unwrap(),
        r"d\x.md"
    );
    assert_eq!(
        normalize_cli_path(dir.path(), dir.path(), r"\lead.md").unwrap(),
        r"\lead.md"
    );
}

#[cfg(unix)]
#[test]
fn test_symlink_with_trailing_slash_or_dot_to_regular_file_fails_as_broken_enotdir() {
    // Arrange: symlinks `trail_slash.py -> real.py/` and `trail_dot.py -> real.py/.`
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("real.py"), "X = 42\n").unwrap();
    let canon = fs::canonicalize(dir.path()).unwrap();
    std::os::unix::fs::symlink("real.py/", dir.path().join("trail_slash.py")).unwrap();
    std::os::unix::fs::symlink("real.py/.", dir.path().join("trail_dot.py")).unwrap();
    std::os::unix::fs::symlink(
        format!("{}/real.py/", canon.display()),
        dir.path().join("abs_trail.py"),
    )
    .unwrap();
    let mut ext = ExtractorRegistry::new();

    // Act & Assert: all three fail extraction as Broken (matching POSIX ENOTDIR)
    for name in ["trail_slash.py", "trail_dot.py", "abs_trail.py"] {
        let resolved = resolve_target_for_extraction_with_cache(&canon, name, None).unwrap();
        assert!(
            resolved.broken_traversal,
            "{name} should mark broken_traversal"
        );
        let err = ext
            .extract(dir.path(), name, Some("X"), SliceKind::Value)
            .unwrap_err();
        assert!(
            matches!(
                err,
                ClaimLockError::TargetResolution {
                    kind: IssueKind::Broken,
                    ..
                }
            ),
            "expected Broken for {name}, got {err:?}"
        );
    }
}

#[test]
fn test_long_missing_paths_resolve_linearly_without_prefix_cache_blowup() {
    // Arrange: 2,000 distinct 254-segment missing paths (~15 B/seg) exercising containment cache
    let dir = TempDir::new().unwrap();
    let canon = fs::canonicalize(dir.path()).unwrap();
    let cache = VerifiedDirCache::new();
    let tail: String = (1..254)
        .map(|i| format!("seg_{i:010}"))
        .collect::<Vec<_>>()
        .join("/");

    // Act
    let start = Instant::now();
    for i in 0..2_000 {
        let path = format!("miss_{i:09}/{tail}");
        let (rel, resolved) =
            resolve_directive_target_with_cache(&canon, &path, Some(&cache)).unwrap();
        assert_eq!(rel, path);
        assert_eq!(resolved.physical, None);
        assert_eq!(resolved.symlink_hops, Vec::<String>::new());
    }
    let elapsed = start.elapsed();

    // Assert: missing tails do not inflate max_prefix_depth and finish well under quadratic time
    assert!(
        cache.max_prefix_depth() <= 1,
        "missing tails inflated max_prefix_depth to {}",
        cache.max_prefix_depth()
    );
    assert!(
        elapsed < Duration::from_secs(10),
        "2,000 x 254-segment missing paths took {elapsed:?}"
    );
}

#[test]
fn test_normalize_cli_path_rejects_parent_traversal_through_file_or_missing_dir() {
    // Arrange (Pass 36 #3)
    let dir = TempDir::new().unwrap();
    let canon = fs::canonicalize(dir.path()).unwrap();
    fs::write(dir.path().join("README.md"), "hi\n").unwrap();

    // Act & Assert: `README.md/..` and `missing_dir/..` must NOT widen scope to repo root
    for bad in ["README.md/..", "missing_dir/..", "README.md/../README.md"] {
        let err = crate::config::normalize_cli_path_with_physical(&canon, &canon, bad).unwrap_err();
        assert!(
            matches!(
                err,
                ClaimLockError::TargetResolution {
                    kind: IssueKind::InvalidTarget,
                    ..
                }
            ),
            "expected InvalidTarget for '{bad}', got: {err:?}"
        );
    }
}

#[cfg(unix)]
#[test]
fn test_verified_dir_cache_preserves_step_count_deterministically() {
    // Arrange (Pass 36 #2): 20-deep dir prefix where a warm cache must still account for `mid` steps
    let dir = TempDir::new().unwrap();
    let canon = fs::canonicalize(dir.path()).unwrap();
    let rel_parts = vec!["d"; 20];
    let mut deep = dir.path().to_path_buf();
    for seg in &rel_parts {
        deep.push(seg);
    }
    fs::create_dir_all(&deep).unwrap();
    fs::write(deep.join("real.txt"), "ok\n").unwrap();
    let warm_rel = format!("{}/real.txt", rel_parts.join("/"));

    let cache = VerifiedDirCache::new();
    let _ = resolve_directive_target_with_cache(&canon, &warm_rel, Some(&cache)).unwrap();

    let mut probe_parts = rel_parts.clone();
    probe_parts.push("real.txt");

    // Act: inspect cached prefix state directly
    let (state, consumed) = find_cached_prefix_state(
        &canon,
        &probe_parts,
        &warm_rel,
        Some(&cache),
        PathValidationMode::DirectiveTarget,
    )
    .unwrap();

    // Assert: `state.steps` equals `consumed` (`20`), never `0`
    assert_eq!(consumed, 20);
    assert_eq!(state.cur_depth, 20);
    assert_eq!(state.steps, 20);
}
