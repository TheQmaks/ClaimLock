use std::fmt::Write as _;
use std::fs;

use tempfile::TempDir;

use super::*;
use crate::config::CONFIG_FILE_NAME;
use crate::test_support::write_file;

pub(super) fn setup_sample_repo() -> TempDir {
    let dir = TempDir::new().unwrap();
    write_file(
        dir.path(),
        "src/handler.py",
        "import boto3\n\nTOPIC = 'orders.v1'\n\ndef process(event: dict) -> bool:\n    c = boto3.client('sqs')\n    c.receive_message(QueueUrl=TOPIC)\n    return True\n",
    );
    write_file(
        dir.path(),
        "docs/features.md",
        "Uses SQS for processing. <!-- claimlock: src/handler.py#process (deps) -->\n\nTopic is orders.v1. <!-- claimlock: src/handler.py#TOPIC (value) -->\n",
    );
    dir
}

fn prune_lock_opts() -> LockOptions {
    LockOptions {
        prune: true,
        ..LockOptions::default()
    }
}

#[test]
fn test_lock_check_stale_anti_rubber_stamp_and_confirm_lifecycle() {
    // Arrange
    let dir = setup_sample_repo();
    let engine = ClaimLockEngine::new(dir.path().to_path_buf());

    // Act: initial check -> UNLOCKED
    let initial = engine.check(&CheckOptions::default()).unwrap();
    assert!(initial.failed);
    assert_eq!(initial.issues.len(), 2);
    assert!(initial.issues.iter().all(|i| i.kind == IssueKind::Unlocked));

    // Act: lock adds both bindings
    let locked = engine.lock(&prune_lock_opts()).unwrap();
    assert!(locked.wrote_lockfile);
    assert_eq!(locked.added.len(), 2);
    assert_eq!(locked.errors, Vec::new());

    let clean = engine.check(&CheckOptions::default()).unwrap();
    assert!(!clean.failed);
    assert_eq!(clean.ok_count, 2);

    // Arrange: drift TOPIC to orders.v2 and add a third UNLOCKED directive
    fs::write(
        dir.path().join("src/handler.py"),
        "import boto3\n\nTOPIC = 'orders.v2'\n\ndef process(event: dict) -> bool:\n    c = boto3.client('sqs')\n    c.receive_message(QueueUrl=TOPIC)\n    return True\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("docs/features.md"),
        "Uses SQS for processing. <!-- claimlock: src/handler.py#process (deps) -->\n\nTopic is orders.v1. <!-- claimlock: src/handler.py#TOPIC (value) -->\n\nHandler file exists. <!-- claimlock: src/handler.py (exists) -->\n",
    )
    .unwrap();

    // Act: lock adds new UNLOCKED but MUST NOT overwrite STALE TOPIC
    let lock2 = engine.lock(&prune_lock_opts()).unwrap();
    assert!(lock2.wrote_lockfile);
    assert_eq!(lock2.added.len(), 1);
    assert_eq!(lock2.untouched_stale.len(), 1);
    assert_eq!(lock2.untouched_stale[0].target, "src/handler.py#TOPIC");

    // Act: check still fails on STALE with claim text & unified diff
    let drifted = engine.check(&CheckOptions::default()).unwrap();
    assert!(drifted.failed);
    assert_eq!(drifted.issues.len(), 1);
    assert_eq!(drifted.issues[0].kind, IssueKind::Stale);
    assert_eq!(drifted.issues[0].claim_text, "Topic is orders.v1.");
    let diff = drifted.issues[0].diff.as_deref().unwrap();
    assert!(diff.contains("-'orders.v1'"));
    assert!(diff.contains("+'orders.v2'"));

    // Act: confirm updates STALE and returns diff
    let confirmed = engine
        .confirm(&ConfirmOptions {
            scope: ConfirmScope::Source("docs/features.md".to_owned()),
            target: Some("src/handler.py#TOPIC".to_owned()),
        })
        .unwrap();
    assert!(confirmed.wrote_lockfile);
    assert_eq!(confirmed.confirmed.len(), 1);
    assert!(
        confirmed.confirmed[0]
            .diff
            .as_deref()
            .unwrap()
            .contains("orders.v2")
    );

    let after_confirm = engine.check(&CheckOptions::default()).unwrap();
    assert!(!after_confirm.failed);
    assert_eq!(after_confirm.ok_count, 3);
}

#[test]
fn test_lock_aborts_atomically_on_broken_and_respects_source_scope_and_prune() {
    // Arrange
    let dir = setup_sample_repo();
    let engine = ClaimLockEngine::new(dir.path().to_path_buf());
    engine.lock(&prune_lock_opts()).unwrap();
    let before_lock = fs::read_to_string(dir.path().join(LOCKFILE_NAME)).unwrap();

    fs::write(
        dir.path().join("docs/broken.md"),
        "Missing symbol. <!-- claimlock: src/handler.py#nonexistent (body) -->\n",
    )
    .unwrap();

    // Act: full lock aborts atomically
    let aborted = engine.lock(&prune_lock_opts()).unwrap();
    let after_abort = fs::read_to_string(dir.path().join(LOCKFILE_NAME)).unwrap();

    // Assert
    assert!(!aborted.wrote_lockfile);
    assert_eq!(aborted.errors.len(), 1);
    assert_eq!(aborted.errors[0].kind, IssueKind::Broken);
    assert_eq!(before_lock, after_abort);

    // Act: remove one directive from docs/features.md and run scoped lock on docs/features.md
    fs::write(
        dir.path().join("docs/features.md"),
        "Uses SQS for processing. <!-- claimlock: src/handler.py#process (deps) -->\n",
    )
    .unwrap();
    let dry = engine
        .lock(&LockOptions {
            sources: vec!["docs/features.md".to_owned()],
            dry_run: true,
            prune: true,
        })
        .unwrap();
    assert!(!dry.wrote_lockfile);
    assert_eq!(dry.pruned.len(), 1);

    let no_prune = engine
        .lock(&LockOptions {
            sources: vec!["docs/features.md".to_owned()],
            dry_run: false,
            prune: false,
        })
        .unwrap();
    assert_eq!(no_prune.pruned, Vec::new());

    let pruned = engine
        .lock(&LockOptions {
            sources: vec!["docs/features.md".to_owned()],
            dry_run: false,
            prune: true,
        })
        .unwrap();
    assert!(pruned.wrote_lockfile);
    assert_eq!(pruned.pruned.len(), 1);
    assert_eq!(pruned.pruned[0].target, "src/handler.py#TOPIC");
}

#[test]
fn test_check_absolute_repo_root_and_status_scan_errors_and_truncated_stale_diff() {
    // Arrange
    let dir = setup_sample_repo();
    let mut long_body = String::from("def big():\n");
    for i in 1..=50 {
        writeln!(long_body, "    v{i} = {i}").unwrap();
    }
    fs::write(dir.path().join("src/big.py"), &long_body).unwrap();
    fs::write(
        dir.path().join("docs/big.md"),
        "Big fn. <!-- claimlock: src/big.py#big (body) -->\n",
    )
    .unwrap();
    let engine = ClaimLockEngine::new(dir.path().to_path_buf());
    engine.lock(&prune_lock_opts()).unwrap();

    // Modify line 49 (beyond 40-line snapshot limit) + add malformed directive
    let mutated = long_body.replace("v49 = 49", "v49 = 999");
    fs::write(dir.path().join("src/big.py"), mutated).unwrap();
    fs::write(
        dir.path().join("docs/bad.md"),
        "Bad. <!-- claimlock: ../escape.py (exists) -->\n",
    )
    .unwrap();

    // Act: passing absolute repo_root path must check whole repo, not 0 bindings
    let abs_rep = engine
        .check(&CheckOptions {
            paths: vec![dir.path().display().to_string()],
            ..CheckOptions::default()
        })
        .unwrap();
    let status = engine.status().unwrap();

    // Assert
    assert!(abs_rep.failed);
    assert_eq!(abs_rep.checked_count, 3);
    let stale = abs_rep
        .issues
        .iter()
        .find(|i| i.kind == IssueKind::Stale)
        .expect("big.py should be STALE");
    assert!(
        stale.diff.as_deref().is_some_and(|d| !d.trim().is_empty()),
        "truncated STALE diff must not be blank"
    );
    assert_eq!(status.counts.get(&BindingStatus::Broken), Some(&1));
    let broken_entry = status
        .entries
        .iter()
        .find(|e| e.status == BindingStatus::Broken)
        .expect("scan error should appear in status");
    assert_eq!(broken_entry.slice, None);
}

#[test]
fn test_confirm_aborts_atomically_on_in_scope_scan_errors() {
    // Arrange: lock valid binding, then drift TOPIC and add a malformed directive in the same doc
    let dir = setup_sample_repo();
    let engine = ClaimLockEngine::new(dir.path().to_path_buf());
    engine.lock(&prune_lock_opts()).unwrap();
    let before = fs::read_to_string(dir.path().join(LOCKFILE_NAME)).unwrap();

    fs::write(
        dir.path().join("src/handler.py"),
        "import boto3\n\nTOPIC = 'orders.v2'\n\ndef process(event: dict) -> bool:\n    c = boto3.client('sqs')\n    c.receive_message(QueueUrl=TOPIC)\n    return True\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("docs/features.md"),
        concat!(
            "Uses SQS for processing. <!-- claimlock: src/handler.py#process (deps) -->\n",
            "Topic is orders.v1. <!-- claimlock: src/handler.py#TOPIC (value) -->\n",
            "Bad anchor. <!-- claimlock: ../escape.py (exists) -->\n",
        ),
    )
    .unwrap();

    // Act
    let rep = engine
        .confirm(&ConfirmOptions {
            scope: ConfirmScope::Source("docs/features.md".to_owned()),
            target: None,
        })
        .unwrap();

    // Assert
    assert!(!rep.wrote_lockfile);
    assert_eq!(rep.confirmed, Vec::new());
    assert_eq!(rep.errors.len(), 1);
    assert_eq!(rep.errors[0].kind, IssueKind::InvalidTarget);
    assert_eq!(
        fs::read_to_string(dir.path().join(LOCKFILE_NAME)).unwrap(),
        before
    );
}

#[test]
fn test_oversized_tracked_source_reports_broken_and_never_prunes() {
    // Arrange: lock docs/features.md, then shrink scan.max_file_bytes below its file size
    let dir = setup_sample_repo();
    let engine = ClaimLockEngine::new(dir.path().to_path_buf());
    engine.lock(&prune_lock_opts()).unwrap();
    let lock_before = fs::read_to_string(dir.path().join(LOCKFILE_NAME)).unwrap();
    fs::write(
        dir.path().join(".claimlock.toml"),
        "[scan]\nmax_file_bytes = 64\n",
    )
    .unwrap();

    // Act
    let check = engine.check(&CheckOptions::default()).unwrap();
    let lock = engine.lock(&prune_lock_opts()).unwrap();
    let confirm = engine
        .confirm(&ConfirmOptions {
            scope: ConfirmScope::Source("docs/features.md".to_owned()),
            target: None,
        })
        .unwrap();
    let status = engine.status().unwrap();

    // Assert: check reports BROKEN (not ORPHAN), lock & confirm abort without modifying lockfile
    assert!(check.failed);
    assert_eq!(check.issues.len(), 2);
    assert!(check.issues.iter().all(|i| i.kind == IssueKind::Broken));
    assert!(
        check
            .issues
            .iter()
            .all(|i| i.detail.contains("max_file_bytes"))
    );

    assert!(!lock.wrote_lockfile);
    assert_eq!(lock.pruned, Vec::new());
    assert_eq!(lock.errors.len(), 2);
    assert!(lock.errors.iter().all(|e| e.kind == IssueKind::Broken));
    assert_eq!(
        fs::read_to_string(dir.path().join(LOCKFILE_NAME)).unwrap(),
        lock_before
    );

    assert!(!confirm.wrote_lockfile);
    assert_eq!(confirm.errors.len(), 2);
    assert!(confirm.errors.iter().all(|e| e.kind == IssueKind::Broken));

    assert_eq!(status.counts.get(&BindingStatus::Broken), Some(&2));
    assert_eq!(status.counts.get(&BindingStatus::Orphan), None);
}

#[test]
fn test_default_scan_exclude_skips_minified_and_bundle_assets_unless_overridden() {
    // Arrange: repo with directives in regular source plus .min.js, .min.css, and .bundle.js
    let dir = TempDir::new().unwrap();
    fs::create_dir_all(dir.path().join("src")).unwrap();
    fs::create_dir_all(dir.path().join("assets")).unwrap();
    fs::write(dir.path().join("src/target.py"), "X = 1\n").unwrap();
    fs::write(
        dir.path().join("src/app.js"),
        "// claimlock: src/target.py#X (value)\nconst x = 1;\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("root.min.js"),
        "// claimlock: src/target.py#X (value)\nvar a=1;\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("assets/vendor.min.js"),
        "// claimlock: src/target.py#X (value)\nvar b=2;\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("assets/site.min.css"),
        "/* claimlock: src/target.py#X (value) */\nbody{margin:0}\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("assets/app.bundle.js"),
        "// claimlock: src/target.py#X (value)\nvar c=3;\n",
    )
    .unwrap();
    let engine = ClaimLockEngine::new(dir.path().to_path_buf());

    // Act 1: default config (no .claimlock.toml) skips minified/bundled assets
    let default_rep = engine.check(&CheckOptions::default()).unwrap();
    let default_sources: Vec<&str> = default_rep
        .issues
        .iter()
        .map(|i| i.source.as_str())
        .collect();

    // Act 2: after `claimlock init`, DEFAULT_CONFIG_TOML also skips minified/bundled assets
    engine.init(&InitOptions::default()).unwrap();
    let init_rep = engine.check(&CheckOptions::default()).unwrap();
    let init_sources: Vec<&str> = init_rep.issues.iter().map(|i| i.source.as_str()).collect();

    // Act 3: explicit `exclude = []` scans all assets including .min.js
    fs::write(dir.path().join(CONFIG_FILE_NAME), "[scan]\nexclude = []\n").unwrap();
    let override_rep = engine.check(&CheckOptions::default()).unwrap();
    let override_sources: Vec<&str> = override_rep
        .issues
        .iter()
        .map(|i| i.source.as_str())
        .collect();

    // Assert
    assert_eq!(default_sources, vec!["src/app.js"]);
    assert_eq!(init_sources, vec!["src/app.js"]);
    assert_eq!(
        override_sources,
        vec![
            "assets/app.bundle.js",
            "assets/site.min.css",
            "assets/vendor.min.js",
            "root.min.js",
            "src/app.js",
        ]
    );
}

#[test]
fn test_engine_accessors_and_claimlock_error_constructors() {
    let dir = TempDir::new().unwrap();
    let sub = dir.path().join("docs");
    let engine = ClaimLockEngine::with_cwd(dir.path().to_path_buf(), sub.clone());
    assert_eq!(engine.repo_root(), dir.path());
    assert_eq!(engine.cwd(), sub.as_path());

    let broken = ClaimLockError::broken_target("a.rs#foo", "missing symbol");
    assert_eq!(broken.code(), "TARGET_ERROR");
    assert_eq!(
        broken.into_target_issue(),
        (IssueKind::Broken, "missing symbol".to_owned())
    );

    let invalid = ClaimLockError::invalid_target("../x", "escapes repo");
    assert_eq!(
        invalid.into_target_issue(),
        (IssueKind::InvalidTarget, "escapes repo".to_owned())
    );

    let unsupported = ClaimLockError::unsupported_slice("a.json#k", "bad slice");
    assert_eq!(
        unsupported.into_target_issue(),
        (IssueKind::UnsupportedSlice, "bad slice".to_owned())
    );

    let cfg_err = ClaimLockError::Config("bad toml".to_owned());
    assert_eq!(
        cfg_err.into_target_issue(),
        (
            IssueKind::Broken,
            "configuration error: bad toml".to_owned()
        )
    );
}

#[test]
fn test_duplicate_binding_metadata_preserved_in_check_and_status() {
    // Arrange
    let dir = setup_sample_repo();
    write_file(
        dir.path(),
        "docs/features.md",
        concat!(
            "First process. <!-- claimlock: src/handler.py#process (deps) -->\n",
            "Dup process. <!-- claimlock: \"./src/handler.py\"#process (deps) -->\n",
            "First topic. <!-- claimlock: src/handler.py#TOPIC (value) id=foo -->\n",
            "Dup topic. <!-- claimlock: ./src/handler.py#TOPIC (value) id=foo -->\n",
        ),
    );
    let engine = ClaimLockEngine::new(dir.path().to_path_buf());

    // Act
    let check = engine.check(&CheckOptions::default()).unwrap();
    let status = engine.status().unwrap();

    // Assert: CheckIssue preserves normalized target, slice, id, and tailored remediation text
    let dup_issues: Vec<&CheckIssue> = check
        .issues
        .iter()
        .filter(|i| i.kind == IssueKind::DuplicateBinding)
        .collect();
    assert_eq!(
        dup_issues,
        vec![
            &CheckIssue {
                kind: IssueKind::DuplicateBinding,
                source: "docs/features.md".to_owned(),
                line: Some(2),
                target: "src/handler.py#process".to_owned(),
                slice: Some(crate::models::SliceKind::Deps),
                claim_text: "Dup process.".to_owned(),
                detail: "duplicate binding in same file (first seen at line 1); add id=<slug> to disambiguate".to_owned(),
                diff: None,
                id: String::new(),
            },
            &CheckIssue {
                kind: IssueKind::DuplicateBinding,
                source: "docs/features.md".to_owned(),
                line: Some(4),
                target: "src/handler.py#TOPIC".to_owned(),
                slice: Some(crate::models::SliceKind::Value),
                claim_text: "Dup topic.".to_owned(),
                detail: "duplicate binding in same file with id=foo (first seen at line 3); use a distinct id=<slug>".to_owned(),
                diff: None,
                id: "foo".to_owned(),
            },
        ]
    );

    // Assert: StatusEntry preserves normalized target, slice, and id for both duplicate errors
    let broken_entries: Vec<&StatusEntry> = status
        .entries
        .iter()
        .filter(|e| e.status == BindingStatus::Broken)
        .collect();
    assert_eq!(
        broken_entries,
        vec![
            &StatusEntry {
                source: "docs/features.md".to_owned(),
                line: Some(2),
                target: "src/handler.py#process".to_owned(),
                slice: Some(crate::models::SliceKind::Deps),
                status: BindingStatus::Broken,
                claim_text: "Dup process.".to_owned(),
                id: String::new(),
            },
            &StatusEntry {
                source: "docs/features.md".to_owned(),
                line: Some(4),
                target: "src/handler.py#TOPIC".to_owned(),
                slice: Some(crate::models::SliceKind::Value),
                status: BindingStatus::Broken,
                claim_text: "Dup topic.".to_owned(),
                id: "foo".to_owned(),
            },
        ]
    );
}

#[test]
fn test_check_rejects_conflicting_options_and_allows_compatible_strict_options() {
    // Arrange
    let dir = setup_sample_repo();
    let engine = ClaimLockEngine::new(dir.path().to_path_buf());
    engine.lock(&prune_lock_opts()).unwrap();

    // Act
    let changed_and_base = engine
        .check(&CheckOptions {
            changed_only: true,
            base_ref: Some("HEAD".to_owned()),
            ..CheckOptions::default()
        })
        .unwrap_err();
    let strict_no_orphan = engine
        .check(&CheckOptions {
            strict: true,
            fail_on_orphan: Some(false),
            ..CheckOptions::default()
        })
        .unwrap_err();
    let strict_no_unlocked = engine
        .check(&CheckOptions {
            strict: true,
            fail_on_unlocked: Some(false),
            ..CheckOptions::default()
        })
        .unwrap_err();
    let strict_none = engine
        .check(&CheckOptions {
            strict: true,
            fail_on_orphan: None,
            fail_on_unlocked: None,
            ..CheckOptions::default()
        })
        .unwrap();
    let strict_true = engine
        .check(&CheckOptions {
            strict: true,
            fail_on_orphan: Some(true),
            fail_on_unlocked: Some(true),
            ..CheckOptions::default()
        })
        .unwrap();

    // Assert
    assert!(matches!(
        changed_and_base,
        ClaimLockError::Usage(ref msg) if msg == "cannot combine changed_only with base_ref"
    ));
    assert!(matches!(
        strict_no_orphan,
        ClaimLockError::Usage(ref msg)
            if msg == "cannot combine strict with fail_on_orphan=false or fail_on_unlocked=false"
    ));
    assert!(matches!(
        strict_no_unlocked,
        ClaimLockError::Usage(ref msg)
            if msg == "cannot combine strict with fail_on_orphan=false or fail_on_unlocked=false"
    ));
    assert!(!strict_none.failed);
    assert_eq!(strict_none.ok_count, 2);
    assert!(!strict_true.failed);
    assert_eq!(strict_true.ok_count, 2);
}
