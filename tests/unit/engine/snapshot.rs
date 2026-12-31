use tempfile::TempDir;

use super::*;
use crate::models::{Binding, DEFAULT_MAX_FILE_BYTES};
use crate::test_support::write_file;

fn make_directive(target_path: &str, selector: Option<&str>, slice: SliceKind) -> Directive {
    let raw_target = match selector {
        Some(sel) => format!("{target_path}#{sel}"),
        None => target_path.to_owned(),
    };
    Directive {
        source: "docs/spec.md".to_owned(),
        line: 1,
        target_path: target_path.to_owned(),
        resolved_target_path: None,
        symlink_hops: Vec::new(),
        selector: selector.map(str::to_owned),
        slice,
        id: String::new(),
        claim_text: "Claim.".to_owned(),
        raw_target,
    }
}

fn new_cache(repo_root: &Path) -> EvidenceCache {
    let canonical_root = canonicalize_repo_root(repo_root).unwrap();
    EvidenceCache::new(
        DEFAULT_MAX_FILE_BYTES,
        canonical_root,
        RepoMounts::default(),
        VerifiedDirCache::new(),
    )
}

#[test]
fn test_prewarm_skips_below_threshold_and_extracts_in_parallel_at_threshold() {
    // Arrange: 4 distinct target files meeting PARALLEL_EXTRACT_FILE_THRESHOLD = 4
    let dir = TempDir::new().unwrap();
    write_file(dir.path(), "src/f0.py", "VAL = 0\nOTHER = 10\n");
    write_file(dir.path(), "src/f1.py", "VAL = 1\n");
    write_file(dir.path(), "src/f2.py", "VAL = 2\n");
    write_file(dir.path(), "src/f3.py", "VAL = 3\n");
    assert_eq!(PARALLEL_EXTRACT_FILE_THRESHOLD, 4);

    let d0_val = make_directive("src/f0.py", Some("VAL"), SliceKind::Value);
    let d0_other = make_directive("src/f0.py", Some("OTHER"), SliceKind::Value);
    let d1 = make_directive("src/f1.py", Some("VAL"), SliceKind::Value);
    let d2 = make_directive("src/f2.py", Some("VAL"), SliceKind::Value);
    let d3 = make_directive("src/f3.py", Some("VAL"), SliceKind::Value);
    let d3_missing = make_directive("src/f3.py", Some("MISSING"), SliceKind::Value);

    let mut seq_cache = new_cache(dir.path());
    let mut par_cache = new_cache(dir.path());

    // Act 1: 3 target files (< threshold) takes sequential early-return path
    seq_cache.prewarm([&d0_val, &d1, &d2]);

    // Assert 1
    assert_eq!(seq_cache.results.len(), 0);
    let seq_ev = seq_cache.extract(&d0_val).unwrap().clone();
    assert_eq!(seq_ev.snapshot.as_deref(), Some("0"));
    assert_eq!(seq_cache.results.len(), 1);

    // Act 2: 4 target files (>= threshold) prewarms all unique queries in parallel
    par_cache.prewarm([&d0_val, &d0_other, &d1, &d2, &d3, &d3_missing]);

    // Assert 2: 6 unique (path, selector, slice) entries populated before extract
    assert_eq!(par_cache.results.len(), 6);
    // Modify f0.py on disk to verify extract serves the prewarmed cached result
    write_file(dir.path(), "src/f0.py", "VAL = 999\nOTHER = 999\n");
    let cached_val = par_cache.extract(&d0_val).unwrap().clone();
    let cached_other = par_cache.extract(&d0_other).unwrap().clone();
    let cached_broken = par_cache.extract(&d3_missing).unwrap_err().0;
    assert_eq!(cached_val, seq_ev);
    assert_eq!(cached_other.snapshot.as_deref(), Some("10"));
    assert_eq!(cached_broken, IssueKind::Broken);

    // Act 3: prewarm skips already-cached keys when counting toward threshold
    write_file(dir.path(), "src/f4.py", "VAL = 4\n");
    write_file(dir.path(), "src/f5.py", "VAL = 5\n");
    let d4 = make_directive("src/f4.py", Some("VAL"), SliceKind::Value);
    let d5 = make_directive("src/f5.py", Some("VAL"), SliceKind::Value);
    par_cache.prewarm([&d0_val, &d1, &d4, &d5]);

    // Assert 3: only 2 uncached target files remained (< 4), so cache size stays 6
    assert_eq!(par_cache.results.len(), 6);
}

#[test]
fn test_extract_caches_hits_and_maps_error_kinds() {
    // Arrange
    let dir = TempDir::new().unwrap();
    write_file(dir.path(), "src/app.py", "TOPIC = 'v1'\n");
    write_file(dir.path(), "cfg.json", "{\"name\": \"demo\"}\n");
    let mut cache = new_cache(dir.path());

    let valid_dir = make_directive("src/app.py", Some("TOPIC"), SliceKind::Value);
    let missing_dir = make_directive("src/app.py", Some("NO_SUCH"), SliceKind::Value);
    let escape_dir = make_directive("../escape.py", None, SliceKind::Exists);
    let unsupported_dir = make_directive("cfg.json", Some("name"), SliceKind::Deps);

    // Act 1: initial miss extracts from disk; subsequent call hits cache even after disk mutation
    let first = cache.extract(&valid_dir).unwrap().clone();
    write_file(dir.path(), "src/app.py", "TOPIC = 'v2'\n");
    let second = cache.extract(&valid_dir).unwrap().clone();

    // Act 2: error variants map to exact IssueKind and are cached
    let missing_kind = cache.extract(&missing_dir).unwrap_err().0;
    write_file(dir.path(), "src/app.py", "TOPIC = 'v2'\nNO_SUCH = 1\n");
    let missing_cached_kind = cache.extract(&missing_dir).unwrap_err().0;
    let escape_kind = cache.extract(&escape_dir).unwrap_err().0;
    let unsupported_kind = cache.extract(&unsupported_dir).unwrap_err().0;

    // Assert
    assert_eq!(first.snapshot.as_deref(), Some("'v1'"));
    assert_eq!(second, first);
    assert_eq!(
        [
            missing_kind,
            missing_cached_kind,
            escape_kind,
            unsupported_kind
        ],
        [
            IssueKind::Broken,
            IssueKind::Broken,
            IssueKind::InvalidTarget,
            IssueKind::UnsupportedSlice,
        ]
    );
    assert_eq!(cache.results.len(), 4);
}

#[test]
fn test_evaluate_status_covers_ok_stale_unlocked_and_broken() {
    // Arrange
    let dir = TempDir::new().unwrap();
    write_file(
        dir.path(),
        "src/app.py",
        "OK_VAL = 1\nSTALE_VAL = 2\nUNLOCKED_VAL = 3\n",
    );
    let mut cache = new_cache(dir.path());

    let ok_dir = make_directive("src/app.py", Some("OK_VAL"), SliceKind::Value);
    let stale_dir = make_directive("src/app.py", Some("STALE_VAL"), SliceKind::Value);
    let unlocked_dir = make_directive("src/app.py", Some("UNLOCKED_VAL"), SliceKind::Value);
    let broken_dir = make_directive("src/app.py", Some("MISSING"), SliceKind::Value);

    let ok_sig = cache.extract(&ok_dir).unwrap().sig.clone();
    let mut lockfile = Lockfile::default();
    for (d, sig) in [
        (&ok_dir, ok_sig),
        (
            &stale_dir,
            "sha256:00000000000000000000000000000000".to_owned(),
        ),
        (
            &broken_dir,
            "sha256:11111111111111111111111111111111".to_owned(),
        ),
    ] {
        let binding = Binding {
            source: d.source.clone(),
            target: d.target(),
            slice: d.slice,
            sig,
            snapshot: None,
            snapshot_truncated: false,
            id: d.id.clone(),
        };
        lockfile.insert_binding(binding.key(), binding);
    }
    let expected = [
        BindingStatus::Ok,
        BindingStatus::Stale,
        BindingStatus::Unlocked,
        BindingStatus::Broken,
    ];

    // Act
    let actual = [
        cache.evaluate_status(&lockfile, &ok_dir),
        cache.evaluate_status(&lockfile, &stale_dir),
        cache.evaluate_status(&lockfile, &unlocked_dir),
        cache.evaluate_status(&lockfile, &broken_dir),
    ];

    // Assert
    assert_eq!(actual, expected);
}

#[test]
fn test_small_run_evidence_cache_reuses_snapshot_root_and_parsed_ast() {
    // Arrange: 1 nested target file (< PARALLEL_EXTRACT_FILE_THRESHOLD) with 2 selectors
    let dir = TempDir::new().unwrap();
    write_file(dir.path(), "src/nested/cfg.py", "A = 'alpha'\nB = 'beta'\n");
    let d_a = make_directive("src/nested/cfg.py", Some("A"), SliceKind::Value);
    let d_b = make_directive("src/nested/cfg.py", Some("B"), SliceKind::Value);
    let mut cache = new_cache(dir.path());

    // Act: prewarm skips (< 4 files); sequential extract reuses verified root and file AST cache
    cache.prewarm([&d_a, &d_b]);
    assert!(cache.results.is_empty());
    let first = cache.extract(&d_a).unwrap().clone();
    std::fs::remove_file(dir.path().join("src/nested/cfg.py")).unwrap();
    let second = cache.extract(&d_b).unwrap().clone();

    // Assert
    assert_eq!(first.snapshot.as_deref(), Some("'alpha'"));
    assert_eq!(second.snapshot.as_deref(), Some("'beta'"));
    assert_eq!(cache.results.len(), 2);
}
