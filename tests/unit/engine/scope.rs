use std::fs;

use tempfile::TempDir;

use super::*;
use crate::engine::tests::setup_sample_repo;
use crate::engine::{ClaimLockEngine, ConfirmOptions, ConfirmScope, InitOptions, LockOptions};
use crate::models::{BindingStatus, IssueKind, format_target};
use crate::test_support::{init_git_repo, run_git};

fn default_prune_lock() -> LockOptions {
    LockOptions {
        prune: true,
        ..LockOptions::default()
    }
}

#[test]
fn test_check_path_filtering_union_scope_and_config_strict_overrides() {
    // Arrange
    let dir = setup_sample_repo();
    fs::write(
        dir.path().join(".claimlock.toml"),
        "[check]\nfail_on_orphan = false\nfail_on_unlocked = false\n",
    )
    .unwrap();
    let engine = ClaimLockEngine::new(dir.path().to_path_buf());
    engine.lock(&default_prune_lock()).unwrap();

    // Drift handler.py + create unrelated orphan in docs/other.md by removing directive
    fs::write(
        dir.path().join("docs/other.md"),
        "Extra doc. <!-- claimlock: src/handler.py (exists) -->\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("src/handler.py"),
        "import boto3\n\nTOPIC = 'orders.v9'\n\ndef process(event: dict) -> bool:\n    c = boto3.client('sqs')\n    c.receive_message(QueueUrl=TOPIC)\n    return True\n",
    )
    .unwrap();

    // Act: passing target file path checks docs/features.md (union source U target)
    let by_target = engine
        .check(&CheckOptions {
            paths: vec!["src/handler.py".to_owned()],
            ..CheckOptions::default()
        })
        .unwrap();
    // Passing docs/other.md only checks UNLOCKED (non-fatal per config unless --strict)
    let non_strict = engine
        .check(&CheckOptions {
            paths: vec!["docs/other.md".to_owned()],
            ..CheckOptions::default()
        })
        .unwrap();
    let strict = engine
        .check(&CheckOptions {
            paths: vec!["docs/other.md".to_owned()],
            strict: true,
            ..CheckOptions::default()
        })
        .unwrap();

    // Assert
    assert!(by_target.failed);
    assert!(
        by_target
            .issues
            .iter()
            .any(|i| i.kind == IssueKind::Stale && i.source == "docs/features.md")
    );
    assert!(!non_strict.failed);
    assert_eq!(non_strict.issues[0].kind, IssueKind::Unlocked);
    assert!(strict.failed);
}

#[test]
fn test_check_changed_only_and_base_ref_in_git_repo() {
    // Arrange
    let dir = setup_sample_repo();
    init_git_repo(dir.path());
    let engine = ClaimLockEngine::new(dir.path().to_path_buf());
    engine.lock(&default_prune_lock()).unwrap();
    run_git(dir.path(), &["add", "."]);
    run_git(dir.path(), &["commit", "-m", "initial"]);

    // Modify target code + add untracked new doc
    fs::write(
        dir.path().join("src/handler.py"),
        "import boto3\n\nTOPIC = 'orders.v2'\n\ndef process(event: dict) -> bool:\n    c = boto3.client('sqs')\n    c.receive_message(QueueUrl=TOPIC)\n    return True\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("docs/new.md"),
        "New claim. <!-- claimlock: src/handler.py (exists) -->\n",
    )
    .unwrap();

    // Act: --changed-only catches STALE (from modified target) + UNLOCKED (from untracked doc)
    let wt_rep = engine
        .check(&CheckOptions {
            changed_only: true,
            ..CheckOptions::default()
        })
        .unwrap();
    assert!(wt_rep.failed);
    assert!(wt_rep.issues.iter().any(|i| i.kind == IssueKind::Stale));
    assert!(wt_rep.issues.iter().any(|i| i.kind == IssueKind::Unlocked));

    // Commit changes on clean worktree and check --base HEAD~1
    run_git(dir.path(), &["add", "."]);
    run_git(dir.path(), &["commit", "-m", "drift"]);
    let base_rep = engine
        .check(&CheckOptions {
            base_ref: Some("HEAD~1".to_owned()),
            ..CheckOptions::default()
        })
        .unwrap();
    assert!(base_rep.failed);
    assert!(base_rep.issues.iter().any(|i| i.kind == IssueKind::Stale));
    assert!(
        base_rep
            .issues
            .iter()
            .any(|i| i.kind == IssueKind::Unlocked)
    );
}

#[test]
fn test_refs_hierarchical_containment_exact_and_status_counts() {
    // Arrange
    let dir = TempDir::new().unwrap();
    fs::create_dir_all(dir.path().join("src")).unwrap();
    fs::create_dir_all(dir.path().join("infra")).unwrap();
    fs::create_dir_all(dir.path().join("docs")).unwrap();
    fs::write(
        dir.path().join("src/queue.rs"),
        "pub struct Handler;\nimpl Handler { pub fn handle(&self) {} }\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("infra/cfg.yaml"),
        "queue:\n  backend: sqs\nqueues:\n  other: kafka\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("docs/arch.md"),
        "# Parent\n## Child\nBody.\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("docs/refs.md"),
        concat!(
            "Whole file. <!-- claimlock: src/queue.rs (exists) -->\n",
            "Struct. <!-- claimlock: src/queue.rs#Handler (signature) -->\n",
            "Method. <!-- claimlock: src/queue.rs#Handler.handle (signature) -->\n",
            "Config key. <!-- claimlock: infra/cfg.yaml#queue.backend -->\n",
            "Unrelated key. <!-- claimlock: infra/cfg.yaml#queues.other -->\n",
            "Section. <!-- claimlock: docs/arch.md#parent/child (body) -->\n",
        ),
    )
    .unwrap();
    let engine = ClaimLockEngine::new(dir.path().to_path_buf());
    engine.lock(&default_prune_lock()).unwrap();

    // Act
    let parent_refs = engine.refs("src/queue.rs#Handler", false).unwrap();
    let method_refs = engine.refs("src/queue.rs#Handler.handle", false).unwrap();
    let exact_refs = engine.refs("src/queue.rs#Handler", true).unwrap();
    let cfg_refs = engine.refs("infra/cfg.yaml#queue", false).unwrap();
    let md_refs = engine.refs("docs/arch.md#parent", false).unwrap();
    let status = engine.status().unwrap();

    // Assert
    assert_eq!(parent_refs.len(), 3);
    assert_eq!(method_refs.len(), 3);
    assert_eq!(exact_refs.len(), 1);
    assert_eq!(exact_refs[0].target, "src/queue.rs#Handler");
    assert_eq!(cfg_refs.len(), 1);
    assert_eq!(cfg_refs[0].target, "infra/cfg.yaml#queue.backend");
    assert_eq!(md_refs.len(), 1);
    assert_eq!(md_refs[0].target, "docs/arch.md#parent/child");
    assert_eq!(status.entries.len(), 6);
    assert_eq!(status.counts.get(&BindingStatus::Ok), Some(&6));
}

#[test]
fn test_deleted_target_reports_broken_under_changed_only_and_base() {
    // Arrange
    let dir = setup_sample_repo();
    init_git_repo(dir.path());
    let engine = ClaimLockEngine::new(dir.path().to_path_buf());
    engine.lock(&default_prune_lock()).unwrap();
    run_git(dir.path(), &["add", "."]);
    run_git(dir.path(), &["commit", "-m", "initial"]);

    // Delete target file
    fs::remove_file(dir.path().join("src/handler.py")).unwrap();

    // Act: --changed-only
    let wt_rep = engine
        .check(&CheckOptions {
            changed_only: true,
            ..CheckOptions::default()
        })
        .unwrap();
    assert!(wt_rep.failed);
    assert!(wt_rep.issues.iter().all(|i| i.kind == IssueKind::Broken));
    assert_eq!(wt_rep.issues.len(), 2);

    // Commit deletion and verify --base HEAD~1
    run_git(dir.path(), &["add", "-A"]);
    run_git(dir.path(), &["commit", "-m", "delete handler"]);
    let base_rep = engine
        .check(&CheckOptions {
            base_ref: Some("HEAD~1".to_owned()),
            ..CheckOptions::default()
        })
        .unwrap();
    assert!(base_rep.failed);
    assert!(base_rep.issues.iter().all(|i| i.kind == IssueKind::Broken));
    assert_eq!(base_rep.issues.len(), 2);
}

#[test]
fn test_check_reports_orphan_via_target_scope_and_validates_all_scope_paths() {
    // Arrange: lock bindings, then remove directive referencing src/handler.py
    let dir = setup_sample_repo();
    let engine = ClaimLockEngine::new(dir.path().to_path_buf());
    engine.lock(&default_prune_lock()).unwrap();
    fs::write(dir.path().join("docs/features.md"), "No bindings left.\n").unwrap();

    // Act: check scoped to target file src/handler.py must surface ORPHANs
    let rep = engine
        .check(&CheckOptions {
            paths: vec!["src/handler.py".to_owned()],
            ..CheckOptions::default()
        })
        .unwrap();
    // Passing "." followed by an escaping path must still fail validation
    let escape_err = engine
        .check(&CheckOptions {
            paths: vec![".".to_owned(), "../escape.py".to_owned()],
            ..CheckOptions::default()
        })
        .unwrap_err();

    // Assert
    assert!(rep.failed);
    assert_eq!(rep.issues.len(), 2);
    assert!(rep.issues.iter().all(|i| i.kind == IssueKind::Orphan));
    assert!(matches!(
        escape_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::InvalidTarget,
            ..
        }
    ));
}

#[test]
fn test_refs_markdown_case_insensitive_and_nested_suffix_matching() {
    // Arrange
    let dir = TempDir::new().unwrap();
    fs::create_dir_all(dir.path().join("docs")).unwrap();
    fs::write(
        dir.path().join("docs/arch.md"),
        "# Backend\n## Configuration\nSQS enabled.\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("docs/guide.md"),
        concat!(
            "Nested. <!-- claimlock: docs/arch.md#Backend/Configuration (body) -->\n",
            "Short. <!-- claimlock: docs/arch.md#configuration (body) -->\n",
        ),
    )
    .unwrap();
    let engine = ClaimLockEngine::new(dir.path().to_path_buf());
    engine.lock(&default_prune_lock()).unwrap();

    // Act
    let by_leaf = engine.refs("docs/arch.md#Configuration", false).unwrap();
    let by_full = engine
        .refs("docs/arch.md#backend/configuration", false)
        .unwrap();
    let exact_only = engine.refs("docs/arch.md#configuration", true).unwrap();

    // Assert
    assert_eq!(by_leaf.len(), 2);
    assert_eq!(by_full.len(), 2);
    assert_eq!(exact_only.len(), 1);
    assert_eq!(exact_only[0].target, "docs/arch.md#configuration");
}

#[test]
fn test_git_worktree_check_succeeds_and_clean_changed_only_is_zero_checked() {
    // Arrange: create a real git repo and a linked `git worktree` (where `.git` is a regular file)
    let dir = setup_sample_repo();
    let wt_parent = TempDir::new().unwrap();
    let wt_path = wt_parent.path().join("linked-wt");
    init_git_repo(dir.path());
    let main_engine = ClaimLockEngine::new(dir.path().to_path_buf());
    main_engine.lock(&default_prune_lock()).unwrap();
    run_git(dir.path(), &["add", "."]);
    run_git(dir.path(), &["commit", "-m", "initial"]);
    run_git(
        dir.path(),
        &[
            "worktree",
            "add",
            "-b",
            "wt-branch",
            wt_path.to_str().unwrap(),
        ],
    );
    assert!(wt_path.join(".git").is_file());

    // Act: check inside the worktree WITHOUT any `.git` exclude config
    let wt_engine = ClaimLockEngine::new(wt_path);
    let full = wt_engine.check(&CheckOptions::default()).unwrap();
    let changed = wt_engine
        .check(&CheckOptions {
            changed_only: true,
            ..CheckOptions::default()
        })
        .unwrap();

    // Assert
    assert!(!full.failed);
    assert_eq!(full.ok_count, 2);
    assert!(!changed.failed);
    assert_eq!(changed.checked_count, 0);
}

#[test]
fn test_scoped_check_discovers_cross_term_changed_and_path_filter_plus_empty_lockfile() {
    // Arrange: git repo with initialized empty lockfile and locked baseline
    let dir = setup_sample_repo();
    init_git_repo(dir.path());
    let engine = ClaimLockEngine::new(dir.path().to_path_buf());
    engine.init(&InitOptions::default()).unwrap();

    // Post-init empty lockfile: checking code target path must still discover unlocked docs
    let post_init = engine
        .check(&CheckOptions {
            paths: vec!["src/handler.py".to_owned()],
            ..CheckOptions::default()
        })
        .unwrap();
    assert!(
        post_init
            .issues
            .iter()
            .any(|i| i.kind == IssueKind::Unlocked && i.source == "docs/features.md")
    );

    // Lock and commit baseline
    engine.lock(&default_prune_lock()).unwrap();
    run_git(dir.path(), &["add", "."]);
    run_git(dir.path(), &["commit", "-m", "initial"]);

    // Add an untracked doc with a broken target pointing into `src/`
    fs::write(
        dir.path().join("docs/new.md"),
        "<!-- claimlock: src/handler.py#missing (body) -->\n",
    )
    .unwrap();

    // Act: combine `<paths>` (`src/`) with `--changed-only` (cross-term: source in G, target in P)
    let cross = engine
        .check(&CheckOptions {
            paths: vec!["src".to_owned()],
            changed_only: true,
            ..CheckOptions::default()
        })
        .unwrap();

    // Assert
    assert!(cross.failed);
    assert!(
        cross
            .issues
            .iter()
            .any(|i| i.kind == IssueKind::Broken && i.source == "docs/new.md")
    );
}

#[test]
fn test_path_scope_ancestor_lookup_matches_dirs_and_rejects_sibling_prefixes() {
    // Arrange
    let scope = PathScope::from_paths(vec![
        "docs/arch.md".to_owned(),
        "src/engine".to_owned(),
        "a/b/c".to_owned(),
    ]);

    // Act & Assert: exact matches and nested descendants match in O(depth)
    assert!(scope.contains("docs/arch.md"));
    assert!(scope.contains("src/engine"));
    assert!(scope.contains("src/engine/mod.rs"));
    assert!(scope.contains("a/b/c/d/e.rs"));

    // Assert: sibling prefixes and parents outside scope do NOT match
    assert!(!scope.contains("docs/arch.mdx"));
    assert!(!scope.contains("src/engine_extra/mod.rs"));
    assert!(!scope.contains("src"));
    assert!(!scope.contains("a/b"));
    assert!(!scope.contains("other.rs"));
}

fn setup_single_locked_binding_repo() -> (TempDir, ClaimLockEngine) {
    let dir = TempDir::new().unwrap();
    fs::create_dir_all(dir.path().join("src")).unwrap();
    fs::create_dir_all(dir.path().join("docs")).unwrap();
    fs::write(
        dir.path().join("src/foo.rs"),
        "pub fn alpha() -> i32 { 1 }\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("docs/existing.md"),
        "Locked claim. <!-- claimlock: src/foo.rs#alpha (signature) -->\n",
    )
    .unwrap();
    let engine = ClaimLockEngine::new(dir.path().to_path_buf());
    engine.lock(&default_prune_lock()).unwrap();
    (dir, engine)
}

#[test]
fn test_scoped_check_catches_new_broken_reverse_dependent_across_modes() {
    // Arrange: repo with 1 locked binding + new docs/new.md containing broken + unlocked directives
    let (dir, engine) = setup_single_locked_binding_repo();
    fs::write(
        dir.path().join("docs/new.md"),
        concat!(
            "Broken claim. <!-- claimlock: src/foo.rs#missing_fn (signature) -->\n",
            "Unlocked claim. <!-- claimlock: src/foo.rs (exists) -->\n",
        ),
    )
    .unwrap();

    // Act: default scoped check, --strict, and --no-fail-unlocked
    let cases = [
        (
            "default",
            CheckOptions {
                paths: vec!["src/foo.rs".to_owned()],
                ..CheckOptions::default()
            },
        ),
        (
            "strict",
            CheckOptions {
                paths: vec!["src/foo.rs".to_owned()],
                strict: true,
                ..CheckOptions::default()
            },
        ),
        (
            "no-fail-unlocked",
            CheckOptions {
                paths: vec!["src/foo.rs".to_owned()],
                fail_on_unlocked: Some(false),
                ..CheckOptions::default()
            },
        ),
    ];

    // Assert: all three modes catch the broken directive AND report the unlocked directive
    for (label, opts) in cases {
        let rep = engine.check(&opts).unwrap();
        assert!(rep.failed, "expected {label} scoped check to fail");
        assert!(
            rep.issues.iter().any(|i| {
                i.kind == IssueKind::Broken
                    && i.source == "docs/new.md"
                    && i.target == "src/foo.rs#missing_fn"
            }),
            "expected {label} scoped check to catch broken directive in docs/new.md, got {:?}",
            rep.issues
        );
        assert!(
            rep.issues.iter().any(|i| {
                i.kind == IssueKind::Unlocked
                    && i.source == "docs/new.md"
                    && i.target == "src/foo.rs"
            }),
            "expected {label} scoped check to catch unlocked directive in docs/new.md, got {:?}",
            rep.issues
        );
    }
}

#[test]
fn test_scoped_check_catches_unlocked_only_reverse_dependent_and_respects_policy() {
    // Arrange: repo with 1 locked binding + new docs/new.md containing an unlocked directive
    let (dir, engine) = setup_single_locked_binding_repo();
    fs::write(
        dir.path().join("docs/new.md"),
        "Unlocked only. <!-- claimlock: src/foo.rs (exists) -->\n",
    )
    .unwrap();

    // Act
    let default_rep = engine
        .check(&CheckOptions {
            paths: vec!["src/foo.rs".to_owned()],
            ..CheckOptions::default()
        })
        .unwrap();
    let strict_rep = engine
        .check(&CheckOptions {
            paths: vec!["src/foo.rs".to_owned()],
            strict: true,
            ..CheckOptions::default()
        })
        .unwrap();
    let allowed_rep = engine
        .check(&CheckOptions {
            paths: vec!["src/foo.rs".to_owned()],
            fail_on_unlocked: Some(false),
            ..CheckOptions::default()
        })
        .unwrap();

    // Assert
    assert!(default_rep.failed);
    assert!(strict_rep.failed);
    assert!(!allowed_rep.failed);
    for rep in [&default_rep, &strict_rep, &allowed_rep] {
        assert!(
            rep.issues
                .iter()
                .any(|i| i.kind == IssueKind::Unlocked && i.source == "docs/new.md")
        );
    }
}

#[test]
fn test_target_matches_query_normalizes_java_overload_selectors_in_non_exact_mode() {
    // Arrange
    let matching_cases = [
        (
            "src/Gson.java#Gson.fromJson(Reader, Type)",
            "Gson.fromJson(Reader,Type)",
        ),
        (
            "src/Gson.java#Gson.fromJson(Reader, Type)",
            "Gson.fromJson(java.io.Reader, java.lang.reflect.Type)",
        ),
        (
            "src/Gson.java#Gson.fromJson(java.io.Reader, java.lang.reflect.Type)",
            "Gson.fromJson(Reader, Type)",
        ),
        (
            "src/Gson.java#Gson.fromJson(List<String>, Type)",
            "Gson.fromJson(List, Type)",
        ),
        (
            "src/Gson.java#Gson.fromJson(Map<String, Integer>, Type)",
            "Gson.fromJson(Map, Type)",
        ),
        (
            "src/Foo.java#Foo.bar(java.lang.String[])",
            "Foo.bar(String[])",
        ),
        (
            "src/Foo.java#Foo.bar(java.lang.String...)",
            "Foo.bar(String...)",
        ),
        ("src/Foo.java#Foo.bar()", "Foo.bar( )"),
        ("src/Gson.java#Gson.fromJson(Reader, Type)", "Gson"),
        ("src/Gson.java#Gson.fromJson(Reader, Type)", "Gson.fromJson"),
        ("src/Gson.java#Gson", "Gson.fromJson(Reader, Type)"),
        ("src/Gson.java#Gson.fromJson", "Gson.fromJson(Reader, Type)"),
        (
            "src/App.java#App.handle(java.util.Map.Entry)",
            "App.handle(Map.Entry)",
        ),
        (
            "src/App.java#App.handle(Map.Entry)",
            "App.handle(java.util.Map.Entry)",
        ),
    ];

    // Act & Assert: non-exact Java matching
    for (binding, query_sel) in matching_cases {
        let (path, _) = split_target(binding);
        assert!(
            target_matches_query(binding, &path, Some(query_sel), false),
            "expected non-exact match for binding '{binding}' and query '{query_sel}'"
        );
    }

    // Act & Assert: exact mode stays strictly literal and non-Java files do not normalize parens
    assert!(!target_matches_query(
        "src/Gson.java#Gson.fromJson(Reader, Type)",
        "src/Gson.java",
        Some("Gson.fromJson(Reader,Type)"),
        true,
    ));
    assert!(target_matches_query(
        "src/Gson.java#Gson.fromJson(Reader, Type)",
        "src/Gson.java",
        Some("Gson.fromJson(Reader, Type)"),
        true,
    ));
    assert!(!target_matches_query(
        "src/foo.rs#Foo.bar(a, b)",
        "src/foo.rs",
        Some("Foo.bar(a,b)"),
        false,
    ));
}

#[test]
fn test_target_matches_query_rejects_mismatched_java_overload_selectors() {
    // Arrange
    let non_matching_cases = [
        (
            "src/Foo.java#Foo.bar(java.util.Date)",
            "Foo.bar(java.sql.Date)",
        ),
        (
            "src/Foo.java#Foo.bar(java.util.Date...)",
            "Foo.bar(java.sql.Date...)",
        ),
        ("src/Foo.java#Foo.bar(int[])", "Foo.bar(java.lang.String[])"),
        (
            "src/Foo.java#Foo.bar(java.lang.String...)",
            "Foo.bar(String)",
        ),
        (
            "src/Gson.java#Gson.fromJson(Reader, Type)",
            "Gson.fromJson(Reader)",
        ),
        ("src/Foo.java#Foo.bar()", "Foo.bar(int)"),
        ("src/Foo.java#Foo.bar(int)", "Foo.baz(int)"),
    ];

    // Act & Assert
    for (binding, query_sel) in non_matching_cases {
        let (path, _) = split_target(binding);
        assert!(
            !target_matches_query(binding, &path, Some(query_sel), false),
            "expected non-exact mismatch for binding '{binding}' and query '{query_sel}'"
        );
    }
}

#[test]
fn test_refs_java_overload_normalization_and_exact_mode() {
    // Arrange
    let dir = TempDir::new().unwrap();
    fs::create_dir_all(dir.path().join("src")).unwrap();
    fs::create_dir_all(dir.path().join("docs")).unwrap();
    fs::write(
        dir.path().join("src/Gson.java"),
        concat!(
            "import java.io.Reader;\n",
            "import java.lang.reflect.Type;\n",
            "public class Gson {\n",
            "    public Object fromJson(Reader r, Type t) { return null; }\n",
            "    public void accept(java.util.Date d) {}\n",
            "    public void accept(java.sql.Date d) {}\n",
            "}\n",
        ),
    )
    .unwrap();
    fs::write(
        dir.path().join("docs/java.md"),
        concat!(
            "Reads JSON. <!-- claimlock: src/Gson.java#Gson.fromJson(Reader, Type) (signature) -->\n",
            "Util date. <!-- claimlock: src/Gson.java#Gson.accept(java.util.Date) (signature) -->\n",
        ),
    )
    .unwrap();
    let engine = ClaimLockEngine::new(dir.path().to_path_buf());
    engine.lock(&default_prune_lock()).unwrap();

    // Act
    let no_space = engine
        .refs("src/Gson.java#Gson.fromJson(Reader,Type)", false)
        .unwrap();
    let qualified = engine
        .refs(
            "src/Gson.java#Gson.fromJson(java.io.Reader, java.lang.reflect.Type)",
            false,
        )
        .unwrap();
    let exact_miss = engine
        .refs("src/Gson.java#Gson.fromJson(Reader,Type)", true)
        .unwrap();
    let exact_hit = engine
        .refs("src/Gson.java#Gson.fromJson(Reader, Type)", true)
        .unwrap();
    let sql_date = engine
        .refs("src/Gson.java#Gson.accept(java.sql.Date)", false)
        .unwrap();

    // Assert
    assert_eq!(no_space.len(), 1);
    assert_eq!(
        no_space[0].target,
        "src/Gson.java#Gson.fromJson(Reader, Type)"
    );
    assert_eq!(qualified.len(), 1);
    assert_eq!(
        qualified[0].target,
        "src/Gson.java#Gson.fromJson(Reader, Type)"
    );
    assert_eq!(exact_miss, Vec::new());
    assert_eq!(exact_hit.len(), 1);
    assert_eq!(
        exact_hit[0].target,
        "src/Gson.java#Gson.fromJson(Reader, Type)"
    );
    assert_eq!(sql_date, Vec::new());
}

#[test]
fn test_refs_java_nested_type_dot_boundary_suffix_matching() {
    // Arrange (Pass 42 #25): `refs` matches `Map.Entry` against locked `java.util.Map.Entry`
    let dir = TempDir::new().unwrap();
    fs::create_dir_all(dir.path().join("src")).unwrap();
    fs::create_dir_all(dir.path().join("docs")).unwrap();
    fs::write(
        dir.path().join("src/App.java"),
        concat!(
            "import java.util.Map;\n",
            "public class App {\n",
            "    public void handle(Map.Entry<String, String> e) {}\n",
            "    public void handle(int x) {}\n",
            "}\n",
        ),
    )
    .unwrap();
    fs::write(
        dir.path().join("docs/app.md"),
        "Handles entry. <!-- claimlock: src/App.java#App.handle(java.util.Map.Entry) (signature) -->\n",
    )
    .unwrap();
    let engine = ClaimLockEngine::new(dir.path().to_path_buf());
    engine.lock(&default_prune_lock()).unwrap();

    // Act
    let hit = engine
        .refs("src/App.java#App.handle(Map.Entry)", false)
        .unwrap();
    let miss = engine
        .refs("src/App.java#App.handle(other.Map.Entry)", false)
        .unwrap();

    // Assert
    assert_eq!(hit.len(), 1);
    assert_eq!(
        hit[0].target,
        "src/App.java#App.handle(java.util.Map.Entry)"
    );
    assert_eq!(miss, Vec::new());
}

#[test]
fn test_format_and_split_target_roundtrip_hash_and_quoted_paths() {
    // Arrange
    let cases = [
        ("src/app.rs", None, "src/app.rs"),
        ("src/app.rs", Some("run"), "src/app.rs#run"),
        ("docs/c#.md", None, "\"docs/c#.md\""),
        ("docs/c#.md", Some("intro"), "\"docs/c#.md\"#intro"),
        ("#readme.md", None, "\"#readme.md\""),
        ("\"quoted\".md", Some("sec"), "\"\\\"quoted\\\".md\"#sec"),
    ];

    // Act & Assert
    for (path, sel, expected) in cases {
        let formatted = format_target(path, sel);
        assert_eq!(formatted, expected);
        let (parsed_path, parsed_sel) = split_target(&formatted);
        assert_eq!(parsed_path.as_ref(), path);
        assert_eq!(parsed_sel, sel);
    }
}

#[test]
fn test_hash_target_filenames_work_in_refs_confirm_and_scoped_orphans() {
    // Arrange: end-to-end repo with `#` in target filenames
    let dir = TempDir::new().unwrap();
    fs::create_dir_all(dir.path().join("docs")).unwrap();
    fs::write(dir.path().join("docs/c#.md"), "# Intro\nFirst version.\n").unwrap();
    fs::write(dir.path().join("#readme.md"), "# Top\nInitial.\n").unwrap();
    fs::write(
        dir.path().join("docs/guide.md"),
        concat!(
            "Exists. <!-- claimlock: \"docs/c#.md\" (exists) -->\n",
            "Section. <!-- claimlock: \"docs/c#.md\"#intro (body) -->\n",
            "Root exists. <!-- claimlock: \"#readme.md\" (exists) -->\n",
            "Root body. <!-- claimlock: \"#readme.md\" (body) -->\n",
        ),
    )
    .unwrap();
    let engine = ClaimLockEngine::new(dir.path().to_path_buf());
    engine.lock(&default_prune_lock()).unwrap();

    // Act & Assert: refs with unquoted and quoted `#` paths
    assert_eq!(engine.refs("docs/c#.md", false).unwrap().len(), 2);
    let sel_unquoted = engine.refs("docs/c#.md#intro", true).unwrap();
    assert_eq!(sel_unquoted.len(), 1);
    assert_eq!(sel_unquoted[0].target, "\"docs/c#.md\"#intro");
    assert_eq!(
        engine.refs("\"docs/c#.md\"#intro", true).unwrap(),
        sel_unquoted
    );
    assert_eq!(engine.refs("#readme.md", false).unwrap().len(), 2);

    // Act & Assert: drift both `#` files and confirm via unquoted & quoted `--target`
    fs::write(dir.path().join("docs/c#.md"), "# Intro\nUpdated.\n").unwrap();
    fs::write(dir.path().join("#readme.md"), "# Top\nUpdated.\n").unwrap();
    let conf_readme = engine
        .confirm(&ConfirmOptions {
            scope: ConfirmScope::All,
            target: Some("#readme.md".to_owned()),
        })
        .unwrap();
    let conf_csharp = engine
        .confirm(&ConfirmOptions {
            scope: ConfirmScope::All,
            target: Some("\"docs/c#.md\"#intro".to_owned()),
        })
        .unwrap();
    assert!(conf_readme.wrote_lockfile && conf_readme.confirmed.len() == 1);
    assert_eq!(conf_readme.confirmed[0].key.target, "\"#readme.md\"");
    assert!(conf_csharp.wrote_lockfile && conf_csharp.confirmed.len() == 1);
    assert_eq!(conf_csharp.confirmed[0].key.target, "\"docs/c#.md\"#intro");
    let after_confirm = engine.check(&CheckOptions::default()).unwrap();
    assert!(!after_confirm.failed && after_confirm.ok_count == 4);

    // Act & Assert: target-scoped check detects orphaned bindings for both `#` paths
    fs::write(dir.path().join("docs/guide.md"), "Cleared.\n").unwrap();
    for path in ["docs/c#.md", "#readme.md"] {
        let rep = engine
            .check(&CheckOptions {
                paths: vec![path.to_owned()],
                strict: true,
                ..CheckOptions::default()
            })
            .unwrap();
        assert!(rep.failed && rep.issues.len() == 2);
        assert!(rep.issues.iter().all(|i| i.kind == IssueKind::Orphan));
    }
}

#[test]
fn test_leading_whitespace_source_and_target_filenames_do_not_alias_trimmed_paths() {
    // Arrange
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("a.txt"), "wrong file\n").unwrap();
    fs::write(dir.path().join(" a.txt"), "right file\n").unwrap();
    fs::write(
        dir.path().join("README.md"),
        "Spaced target. <!-- claimlock: \" a.txt\" (body) -->\n",
    )
    .unwrap();
    fs::write(
        dir.path().join(" README.md"),
        "Spaced source. <!-- claimlock: a.txt (exists) -->\n",
    )
    .unwrap();
    let engine = ClaimLockEngine::new(dir.path().to_path_buf());

    // Act
    let locked = engine.lock(&default_prune_lock()).unwrap();
    let checked = engine.check(&CheckOptions::default()).unwrap();
    let refs_spaced = engine.refs(" a.txt", false).unwrap();
    let refs_quoted = engine.refs("\" a.txt\"", true).unwrap();
    let refs_plain = engine.refs("a.txt", false).unwrap();

    // Assert: both sources scanned once without aliasing, and `" a.txt"` locked its own content
    assert_eq!(locked.errors, Vec::new());
    assert_eq!(locked.added.len(), 2);
    assert!(!checked.failed);
    assert_eq!(checked.checked_count, 2);
    assert_eq!(checked.ok_count, 2);

    let lockfile = crate::lockfile::load_lockfile(dir.path()).unwrap();
    let spaced_binding = lockfile
        .bindings()
        .values()
        .find(|b| b.source == "README.md")
        .unwrap();
    assert_eq!(spaced_binding.target, "\" a.txt\"");
    assert_eq!(spaced_binding.snapshot.as_deref(), Some("right file"));
    assert!(
        lockfile
            .bindings()
            .values()
            .any(|b| b.source == " README.md" && b.target == "a.txt")
    );

    assert_eq!(refs_spaced.len(), 1);
    assert_eq!(refs_spaced[0].source, "README.md");
    assert_eq!(refs_quoted, refs_spaced);
    assert_eq!(refs_plain.len(), 1);
    assert_eq!(refs_plain[0].source, " README.md");
}

#[test]
fn test_changed_only_expands_untracked_nested_git_dir_entries_without_prefix_aliasing() {
    // Arrange: outer git repo with committed baseline + untracked nested git repo `nested/`
    let dir = setup_sample_repo();
    init_git_repo(dir.path());
    let engine = ClaimLockEngine::new(dir.path().to_path_buf());
    engine.lock(&default_prune_lock()).unwrap();
    run_git(dir.path(), &["add", "."]);
    run_git(dir.path(), &["commit", "-m", "initial"]);

    // Create committed sibling `nested_other/` with an unlocked directive (must NOT match `nested/`)
    fs::create_dir_all(dir.path().join("nested_other")).unwrap();
    fs::write(
        dir.path().join("nested_other/doc.md"),
        "Sibling. <!-- claimlock: src/handler.py (exists) -->\n",
    )
    .unwrap();
    run_git(dir.path(), &["add", "nested_other"]);
    run_git(dir.path(), &["commit", "-m", "add sibling"]);

    // Create untracked nested git repo `nested/` (git status -z -uall emits `?? nested/`)
    let nested = dir.path().join("nested");
    fs::create_dir_all(nested.join("docs")).unwrap();
    init_git_repo(&nested);
    fs::write(
        nested.join("docs/guide.md"),
        "Nested claim. <!-- claimlock: src/handler.py (exists) -->\n",
    )
    .unwrap();

    // Act
    let rep = engine
        .check(&CheckOptions {
            changed_only: true,
            ..CheckOptions::default()
        })
        .unwrap();

    // Assert: `nested/docs/guide.md` is detected, `nested_other/doc.md` is not
    assert!(rep.failed);
    assert!(
        rep.issues
            .iter()
            .any(|i| i.kind == IssueKind::Unlocked && i.source == "nested/docs/guide.md"),
        "expected nested/docs/guide.md in changed-only report, got {:?}",
        rep.issues
    );
    assert!(
        !rep.issues.iter().any(|i| i.source == "nested_other/doc.md"),
        "sibling prefix nested_other/doc.md must not match nested/: {:?}",
        rep.issues
    );
}

#[cfg(unix)]
#[test]
fn test_symlinked_targets_and_cli_sources_match_physical_paths_in_scoped_check_refs_and_confirm() {
    // Arrange: file symlink `src/alias.py -> real.py`, dir symlinks `lib/link -> real` and
    // `docs -> documentation`, plus anchors targeting logical symlink paths.
    let dir = TempDir::new().unwrap();
    fs::create_dir_all(dir.path().join("src")).unwrap();
    fs::create_dir_all(dir.path().join("lib/real")).unwrap();
    fs::create_dir_all(dir.path().join("documentation")).unwrap();
    fs::write(dir.path().join("src/real.py"), "def f():\n    return 1\n").unwrap();
    fs::write(dir.path().join("lib/real/m.py"), "def g():\n    return 2\n").unwrap();
    std::os::unix::fs::symlink("real.py", dir.path().join("src/alias.py")).unwrap();
    std::os::unix::fs::symlink("real", dir.path().join("lib/link")).unwrap();
    std::os::unix::fs::symlink("documentation", dir.path().join("docs")).unwrap();
    fs::write(
        dir.path().join("documentation/guide.md"),
        concat!(
            "Alias fn. <!-- claimlock: src/alias.py#f (body) -->\n",
            "Dir symlink fn. <!-- claimlock: lib/link/m.py#g (body) -->\n",
        ),
    )
    .unwrap();
    init_git_repo(dir.path());
    let engine = ClaimLockEngine::new(dir.path().to_path_buf());
    assert_eq!(engine.lock(&default_prune_lock()).unwrap().added.len(), 2);
    run_git(dir.path(), &["add", "."]);
    run_git(dir.path(), &["commit", "-m", "initial"]);

    // Edit the physical target files
    fs::write(dir.path().join("src/real.py"), "def f():\n    return 99\n").unwrap();
    fs::write(
        dir.path().join("lib/real/m.py"),
        "def g():\n    return 100\n",
    )
    .unwrap();

    // Act: changed-only, base-ref, logical CLI source path, physical refs, and physical confirm
    let changed = engine
        .check(&CheckOptions {
            changed_only: true,
            ..CheckOptions::default()
        })
        .unwrap();
    let by_symlink_doc = engine
        .check(&CheckOptions {
            paths: vec!["docs/guide.md".to_owned()],
            ..CheckOptions::default()
        })
        .unwrap();
    let refs_real_file = engine.refs("src/real.py", false).unwrap();
    let refs_real_exact = engine.refs("src/real.py#f", true).unwrap();
    let refs_real_dir = engine.refs("lib/real", false).unwrap();

    run_git(dir.path(), &["add", "."]);
    run_git(dir.path(), &["commit", "-m", "drift physical targets"]);
    let by_base = engine
        .check(&CheckOptions {
            base_ref: Some("HEAD~1".to_owned()),
            ..CheckOptions::default()
        })
        .unwrap();

    let confirmed = engine
        .confirm(&ConfirmOptions {
            scope: ConfirmScope::Source("docs/guide.md".to_owned()),
            target: Some("src/real.py#f".to_owned()),
        })
        .unwrap();

    // Assert
    assert!(changed.failed && changed.issues.len() == 2);
    assert!(changed.issues.iter().all(|i| i.kind == IssueKind::Stale));
    assert!(by_symlink_doc.failed && by_symlink_doc.issues.len() == 2);
    assert!(by_base.failed && by_base.issues.len() == 2);
    assert_eq!(refs_real_file.len(), 1);
    assert_eq!(refs_real_file[0].target, "src/alias.py#f");
    assert_eq!(refs_real_exact, refs_real_file);
    assert_eq!(refs_real_dir.len(), 1);
    assert_eq!(refs_real_dir[0].target, "lib/link/m.py#g");
    assert!(confirmed.wrote_lockfile && confirmed.confirmed.len() == 1);
    assert_eq!(confirmed.confirmed[0].key.target, "src/alias.py#f");
}

#[cfg(unix)]
#[test]
fn test_changed_only_and_base_detect_retargeted_dir_symlink_and_intermediate_chain_hop() {
    // Arrange (A1a + A1b): dir symlink `pkg -> v1` and chain `link.py -> alias.py -> a.py`
    let dir = TempDir::new().unwrap();
    fs::create_dir_all(dir.path().join("v1")).unwrap();
    fs::create_dir_all(dir.path().join("v2")).unwrap();
    fs::write(dir.path().join("v1/mod.py"), "def f():\n    return 1\n").unwrap();
    fs::write(dir.path().join("v2/mod.py"), "def f():\n    return 2\n").unwrap();
    fs::write(dir.path().join("a.py"), "def g():\n    return 10\n").unwrap();
    fs::write(dir.path().join("b.py"), "def g():\n    return 20\n").unwrap();
    std::os::unix::fs::symlink("v1", dir.path().join("pkg")).unwrap();
    std::os::unix::fs::symlink("a.py", dir.path().join("alias.py")).unwrap();
    std::os::unix::fs::symlink("alias.py", dir.path().join("link.py")).unwrap();
    fs::write(
        dir.path().join("README.md"),
        concat!(
            "Dir link. <!-- claimlock: pkg/mod.py#f (body) -->\n",
            "Chain link. <!-- claimlock: link.py#g (body) -->\n",
        ),
    )
    .unwrap();
    init_git_repo(dir.path());
    let engine = ClaimLockEngine::new(dir.path().to_path_buf());
    assert_eq!(engine.lock(&default_prune_lock()).unwrap().added.len(), 2);
    run_git(dir.path(), &["add", "."]);
    run_git(dir.path(), &["commit", "-m", "initial"]);

    // Retarget BOTH `pkg -> v2` and intermediate hop `alias.py -> b.py`
    fs::remove_file(dir.path().join("pkg")).unwrap();
    std::os::unix::fs::symlink("v2", dir.path().join("pkg")).unwrap();
    fs::remove_file(dir.path().join("alias.py")).unwrap();
    std::os::unix::fs::symlink("b.py", dir.path().join("alias.py")).unwrap();

    // Act: --changed-only
    let wt_rep = engine
        .check(&CheckOptions {
            changed_only: true,
            ..CheckOptions::default()
        })
        .unwrap();

    // Commit retargets and verify --base HEAD~1
    run_git(dir.path(), &["add", "."]);
    run_git(dir.path(), &["commit", "-m", "retarget symlinks"]);
    let base_rep = engine
        .check(&CheckOptions {
            base_ref: Some("HEAD~1".to_owned()),
            ..CheckOptions::default()
        })
        .unwrap();

    // Assert: both --changed-only and --base catch BOTH stale bindings
    assert!(wt_rep.failed && wt_rep.issues.len() == 2, "{wt_rep:?}");
    assert!(wt_rep.issues.iter().all(|i| i.kind == IssueKind::Stale));
    assert!(
        base_rep.failed && base_rep.issues.len() == 2,
        "{base_rep:?}"
    );
    assert!(base_rep.issues.iter().all(|i| i.kind == IssueKind::Stale));
}

#[test]
fn test_changed_only_and_base_detect_submodule_bump_and_dirty_submodule_edit() {
    // Arrange (A1c): real git submodule `lib` containing `m.py` anchored in README.md
    let outer = TempDir::new().unwrap();
    let sub_origin = outer.path().join("sub_origin");
    let main_repo = outer.path().join("main_repo");
    fs::create_dir_all(&sub_origin).unwrap();
    fs::create_dir_all(&main_repo).unwrap();
    init_git_repo(&sub_origin);
    fs::write(sub_origin.join("m.py"), "def f():\n    return 1\n").unwrap();
    run_git(&sub_origin, &["add", "m.py"]);
    run_git(&sub_origin, &["commit", "-m", "sub v1"]);

    init_git_repo(&main_repo);
    run_git(
        &main_repo,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            &sub_origin.to_string_lossy(),
            "lib",
        ],
    );
    fs::write(
        main_repo.join("README.md"),
        "Submodule fn. <!-- claimlock: lib/m.py#f (body) -->\n",
    )
    .unwrap();
    let engine = ClaimLockEngine::new(main_repo.clone());
    assert_eq!(engine.lock(&default_prune_lock()).unwrap().added.len(), 1);
    run_git(&main_repo, &["add", "."]);
    run_git(&main_repo, &["commit", "-m", "initial with submodule"]);

    // Act 1: dirty edit inside submodule worktree -> caught by `--changed-only`
    fs::write(main_repo.join("lib/m.py"), "def f():\n    return 2\n").unwrap();
    let dirty_rep = engine
        .check(&CheckOptions {
            changed_only: true,
            ..CheckOptions::default()
        })
        .unwrap();

    // Act 2: commit inside submodule and bump gitlink in main repo -> caught by `--base HEAD~1`
    run_git(&main_repo.join("lib"), &["add", "m.py"]);
    run_git(
        &main_repo.join("lib"),
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-m",
            "sub v2",
        ],
    );
    run_git(&main_repo, &["add", "lib"]);
    run_git(&main_repo, &["commit", "-m", "bump submodule"]);
    let base_rep = engine
        .check(&CheckOptions {
            base_ref: Some("HEAD~1".to_owned()),
            ..CheckOptions::default()
        })
        .unwrap();

    // Assert
    assert!(
        dirty_rep.failed && dirty_rep.issues.len() == 1,
        "{dirty_rep:?}"
    );
    assert_eq!(dirty_rep.issues[0].kind, IssueKind::Stale);
    assert!(
        base_rep.failed && base_rep.issues.len() == 1,
        "{base_rep:?}"
    );
    assert_eq!(base_rep.issues[0].kind, IssueKind::Stale);
}

#[test]
fn test_git_changed_scope_matches_ancestor_submodule_and_dir_symlink_entries() {
    // Arrange (A1a + A1c)
    let scope =
        GitChangedScope::from_paths(BTreeSet::from(["pkg".to_owned(), "vendor/sub".to_owned()]));

    // Assert
    assert!(scope.contains("pkg/mod.py"));
    assert!(scope.contains("pkg/nested/mod.py"));
    assert!(!scope.contains("pkg_other/mod.py"));
    assert!(scope.contains("vendor/sub/lib/m.py"));
    assert!(!scope.contains("vendor/sub2/lib/m.py"));
}

#[cfg(any(target_os = "macos", windows))]
#[test]
fn test_case_mismatched_target_path_fails_closed_as_broken_and_still_blocks_escapes() {
    // Arrange (A2): real file is `src/mod.py`, anchor uses `Src/Mod.py`
    let outer = TempDir::new().unwrap();
    let repo = outer.path().join("repo");
    fs::create_dir_all(repo.join("src")).unwrap();
    fs::write(repo.join("src/mod.py"), "def f():\n    return 1\n").unwrap();
    fs::write(outer.path().join("secret.txt"), "secret\n").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(outer.path().join("secret.txt"), repo.join("src/escape.txt"))
        .unwrap();
    fs::write(
        repo.join("README.md"),
        "Wrong case. <!-- claimlock: Src/Mod.py#f (body) -->\n",
    )
    .unwrap();
    #[cfg(unix)]
    let engine = ClaimLockEngine::new(repo.clone());
    #[cfg(not(unix))]
    let engine = ClaimLockEngine::new(repo);

    // Act
    let lock_rep = engine.lock(&default_prune_lock()).unwrap();
    let check_rep = engine.check(&CheckOptions::default()).unwrap();

    // Assert: case mismatch fails closed as BROKEN (matching Linux) instead of silently locking
    assert_eq!(lock_rep.errors.len(), 1);
    assert_eq!(lock_rep.errors[0].kind, IssueKind::Broken);
    assert!(check_rep.failed);
    assert_eq!(check_rep.issues[0].kind, IssueKind::Broken);

    // Escaping symlink referenced with wrong case MUST still fail closed as InvalidTarget
    #[cfg(unix)]
    {
        fs::write(
            repo.join("README.md"),
            "Escape. <!-- claimlock: Src/Escape.txt (exists) -->\n",
        )
        .unwrap();
        let esc_rep = engine.check(&CheckOptions::default()).unwrap();
        assert!(esc_rep.failed);
        assert_eq!(esc_rep.issues[0].kind, IssueKind::InvalidTarget);
    }
}

#[cfg(unix)]
#[test]
fn test_scoped_check_and_refs_surface_two_hop_symlink_escapes_and_intermediate_hops() {
    // Arrange (Pass 35 #4 & #12): link1 -> link2 -> real.py, then re-point link2 outside repo
    use std::os::unix::fs::symlink;

    let outer = TempDir::new().unwrap();
    let repo = outer.path().join("repo");
    fs::create_dir_all(repo.join("src")).unwrap();
    fs::create_dir_all(repo.join("docs")).unwrap();
    fs::write(repo.join("src/real.py"), "def f():\n    return 1\n").unwrap();
    fs::write(outer.path().join("outside.py"), "def f():\n    return 2\n").unwrap();
    symlink("src/real.py", repo.join("link2")).unwrap();
    symlink("link2", repo.join("link1")).unwrap();
    fs::write(
        repo.join("docs/spec.md"),
        "Claim. <!-- claimlock: link1#f (body) -->\n",
    )
    .unwrap();
    init_git_repo(&repo);
    let engine = ClaimLockEngine::new(repo.clone());
    engine.lock(&default_prune_lock()).unwrap();
    run_git(&repo, &["add", "."]);
    run_git(&repo, &["commit", "-m", "initial"]);

    // Verify `refs` finds directive via intermediate symlink hop `link2`
    let hop_refs = engine.refs("link2", false).unwrap();
    assert_eq!(hop_refs.len(), 1, "expected hop match: {hop_refs:?}");
    assert_eq!(hop_refs[0].target, "link1#f");

    // Mutate intermediate hop `link2` to escape outside repo
    fs::remove_file(repo.join("link2")).unwrap();
    symlink(outer.path().join("outside.py"), repo.join("link2")).unwrap();

    // Act: both `--changed-only` and `--base HEAD~1` (after commit) MUST surface InvalidTarget
    let changed_rep = engine
        .check(&CheckOptions {
            changed_only: true,
            ..CheckOptions::default()
        })
        .unwrap();
    run_git(&repo, &["add", "link2"]);
    run_git(&repo, &["commit", "-m", "escape link2"]);
    let base_rep = engine
        .check(&CheckOptions {
            base_ref: Some("HEAD~1".to_owned()),
            ..CheckOptions::default()
        })
        .unwrap();

    // Assert
    for rep in [&changed_rep, &base_rep] {
        assert!(rep.failed, "scoped check missed symlink escape: {rep:?}");
        assert!(
            rep.issues
                .iter()
                .any(|i| i.kind == IssueKind::InvalidTarget),
            "expected InvalidTarget: {rep:?}"
        );
    }
}

#[cfg(target_os = "macos")]
#[test]
fn test_macos_apfs_unicode_folding_and_unreadable_dir_fail_closed_as_broken() {
    // Arrange (Pass 35 #5): APFS multi-char folding (ß/ss, ſ/s) and chmod 0111 dir
    use std::os::unix::fs::PermissionsExt;

    let outer = TempDir::new().unwrap();
    let repo = outer.path().join("repo");
    let hidden = repo.join("hidden");
    fs::create_dir_all(&hidden).unwrap();
    fs::write(repo.join("ß.py"), "def f():\n    return 1\n").unwrap();
    fs::write(hidden.join("real.py"), "def g():\n    return 2\n").unwrap();
    fs::write(
        repo.join(".claimlock.toml"),
        "[scan]\nexclude = [\"hidden/**\"]\n",
    )
    .unwrap();
    fs::write(
        repo.join("README.md"),
        concat!(
            "Fold. <!-- claimlock: ss.py#f (body) -->\n",
            "Perm. <!-- claimlock: hidden/REAL.py#g (body) -->\n",
        ),
    )
    .unwrap();
    fs::set_permissions(&hidden, fs::Permissions::from_mode(0o111)).unwrap();

    // Act
    let engine = ClaimLockEngine::new(repo);
    let rep = engine.check(&CheckOptions::default()).unwrap();

    // Restore permissions before TempDir cleanup
    fs::set_permissions(&hidden, fs::Permissions::from_mode(0o755)).unwrap();

    // Assert: both fail closed as Broken rather than silently matching
    assert!(rep.failed);
    assert_eq!(rep.issues.len(), 2, "got: {:?}", rep.issues);
    assert!(rep.issues.iter().all(|i| i.kind == IssueKind::Broken));
}

#[cfg(unix)]
#[test]
fn test_scoped_and_changed_only_check_surface_duplicate_binding_and_modifier_errors_via_symlinks() {
    // Arrange (Pass 36 #1 & #4)
    let dir = TempDir::new().unwrap();
    init_git_repo(dir.path());
    fs::write(dir.path().join("real.rs"), "pub fn f() -> i32 { 1 }\n").unwrap();
    std::os::unix::fs::symlink("real.rs", dir.path().join("link.rs")).unwrap();
    fs::write(
        dir.path().join("doc.md"),
        "One. <!-- claimlock: link.rs#f (signature) -->\n",
    )
    .unwrap();
    let engine = ClaimLockEngine::new(dir.path().to_path_buf());
    engine.lock(&default_prune_lock()).unwrap();
    // Add duplicate binding + malformed modifier + empty selector targeting link.rs -> real.rs
    fs::write(
        dir.path().join("doc.md"),
        concat!(
            "One. <!-- claimlock: link.rs#f (signature) -->\n",
            "Dup. <!-- claimlock: link.rs#f (signature) -->\n",
            "BadMod. <!-- claimlock: link.rs#f (bogus_slice) -->\n",
            "EmptySel. <!-- claimlock: link.rs# (signature) -->\n",
        ),
    )
    .unwrap();
    run_git(dir.path(), &["add", "."]);
    run_git(dir.path(), &["commit", "-m", "baseline"]);
    // Formatting-only edit to physical target `real.rs`
    fs::write(dir.path().join("real.rs"), "pub fn f() -> i32 {  1  }\n").unwrap();

    // Act
    let by_path = engine
        .check(&CheckOptions {
            paths: vec!["real.rs".to_owned()],
            ..CheckOptions::default()
        })
        .unwrap();
    let by_changed = engine
        .check(&CheckOptions {
            changed_only: true,
            ..CheckOptions::default()
        })
        .unwrap();

    // Assert: both scoped checks surface DuplicateBinding, UnsupportedSlice, and InvalidTarget
    for rep in [&by_path, &by_changed] {
        assert!(rep.failed, "scoped check missed errors: {rep:?}");
        assert!(
            rep.issues
                .iter()
                .any(|i| i.kind == IssueKind::DuplicateBinding),
            "missing DuplicateBinding: {:?}",
            rep.issues
        );
        assert!(
            rep.issues
                .iter()
                .any(|i| i.kind == IssueKind::UnsupportedSlice),
            "missing UnsupportedSlice: {:?}",
            rep.issues
        );
        assert!(
            rep.issues
                .iter()
                .any(|i| i.kind == IssueKind::InvalidTarget),
            "missing InvalidTarget (empty selector): {:?}",
            rep.issues
        );
    }
}

#[cfg(target_os = "macos")]
#[test]
fn test_macos_changed_only_detects_hardlinked_escaping_symlinks_and_0111_wrong_case_symlinks() {
    // Arrange (Pass 36 #5a & #5b)
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command;

    let outer = TempDir::new().unwrap();
    let outside = outer.path().join("secret.txt");
    fs::write(&outside, "secret\n").unwrap();
    let repo = outer.path().join("repo");
    fs::create_dir_all(repo.join("Hidden")).unwrap();
    init_git_repo(&repo);
    fs::write(
        repo.join(".claimlock.toml"),
        "[scan]\nexclude = [\"Hidden/**\"]\n",
    )
    .unwrap();

    // (a) hard-linked symlinks sharing one inode: link_a (untracked) & link_b (committed)
    std::os::unix::fs::symlink(&outside, repo.join("link_a")).unwrap();
    let ln_status = Command::new("ln")
        .arg("-P")
        .arg(repo.join("link_a"))
        .arg(repo.join("link_b"))
        .status()
        .unwrap();
    assert!(ln_status.success(), "ln -P failed");

    // (b) tracked escaping symlink inside chmod 0111 Hidden/ modified after baseline commit
    fs::write(repo.join("safe.txt"), "ok\n").unwrap();
    std::os::unix::fs::symlink("../safe.txt", repo.join("Hidden/link")).unwrap();
    fs::write(
        repo.join("doc.md"),
        concat!(
            "A. <!-- claimlock: LINK_A (exists) -->\n",
            "B. <!-- claimlock: LINK_B (exists) -->\n",
            "H. <!-- claimlock: hidden/LINK (exists) -->\n",
        ),
    )
    .unwrap();
    run_git(
        &repo,
        &[
            "add",
            ".claimlock.toml",
            "doc.md",
            "link_b",
            "safe.txt",
            "Hidden/link",
        ],
    );
    run_git(&repo, &["commit", "-m", "baseline"]);
    fs::remove_file(repo.join("Hidden/link")).unwrap();
    std::os::unix::fs::symlink(&outside, repo.join("Hidden/link")).unwrap();
    fs::set_permissions(repo.join("Hidden"), fs::Permissions::from_mode(0o111)).unwrap();

    // Act: `--changed-only` sees untracked `link_a` and modified tracked `Hidden/link`
    let engine = ClaimLockEngine::new(repo.clone());
    let rep = engine
        .check(&CheckOptions {
            changed_only: true,
            ..CheckOptions::default()
        })
        .unwrap();

    // Restore permissions before TempDir cleanup
    fs::set_permissions(repo.join("Hidden"), fs::Permissions::from_mode(0o755)).unwrap();

    // Assert: both `LINK_A` (hard-linked symlink) and `hidden/LINK` (0111 dir wrong-case) are caught
    assert!(rep.failed, "changed-only missed escaping symlinks: {rep:?}");
    assert!(
        rep.issues.iter().any(|i| i.target == "LINK_A"),
        "missed hard-linked symlink LINK_A: {:?}",
        rep.issues
    );
    assert!(
        rep.issues.iter().any(|i| i.target == "hidden/LINK"),
        "missed 0111 wrong-case symlink hidden/LINK: {:?}",
        rep.issues
    );
}

#[cfg(unix)]
#[test]
fn test_scoped_check_and_refs_with_parent_dir_keep_logical_symlink_for_broken_traversal() {
    // Arrange (Pass 37 #15): `file_link -> real.txt` and directive targeting `file_link/child`
    let dir = TempDir::new().unwrap();
    fs::create_dir_all(dir.path().join("sub")).unwrap();
    fs::write(dir.path().join("real.txt"), "hello\n").unwrap();
    std::os::unix::fs::symlink("real.txt", dir.path().join("file_link")).unwrap();
    fs::write(
        dir.path().join("doc.md"),
        "Broken traversal. <!-- claimlock: file_link/child (exists) -->\n",
    )
    .unwrap();
    let root_engine = ClaimLockEngine::new(dir.path().to_path_buf());
    let sub_engine = ClaimLockEngine::with_cwd(dir.path().to_path_buf(), dir.path().join("sub"));

    // Act
    let root_check = root_engine
        .check(&CheckOptions {
            paths: vec!["file_link".to_owned()],
            ..CheckOptions::default()
        })
        .unwrap();
    let sub_check = sub_engine
        .check(&CheckOptions {
            paths: vec!["../file_link".to_owned()],
            ..CheckOptions::default()
        })
        .unwrap();
    let root_refs = root_engine.refs("file_link", false).unwrap();
    let sub_refs = sub_engine.refs("../file_link", false).unwrap();

    // Assert
    assert!(root_check.failed);
    assert!(
        sub_check.failed,
        "sub check missed broken traversal: {sub_check:?}"
    );
    assert!(
        sub_check
            .issues
            .iter()
            .any(|i| i.kind == IssueKind::Broken && i.target == "file_link/child"),
        "{:?}",
        sub_check.issues
    );
    assert_eq!(root_refs.len(), 1);
    assert_eq!(sub_refs, root_refs);
}

#[test]
fn test_refs_rust_colon_paths_and_trait_impl_selectors() {
    // Arrange
    let dir = TempDir::new().unwrap();
    fs::create_dir_all(dir.path().join("src")).unwrap();
    fs::create_dir_all(dir.path().join("docs")).unwrap();
    fs::write(
        dir.path().join("src/env.rs"),
        concat!(
            "pub struct EnvVars;\n",
            "impl EnvVars { pub const API_URL: &'static str = \"https://api.example\"; }\n",
            "pub mod nested {\n",
            "    pub struct ImplName;\n",
            "    impl core::str::FromStr for ImplName {\n",
            "        type Err = ();\n",
            "        fn from_str(_s: &str) -> Result<Self, ()> { Ok(Self) }\n",
            "    }\n",
            "}\n",
        ),
    )
    .unwrap();
    fs::write(
        dir.path().join("docs/rust.md"),
        concat!(
            "Const. <!-- claimlock: src/env.rs#EnvVars::API_URL (value) -->\n",
            "Trait. <!-- claimlock: src/env.rs#nested::ImplName::FromStr.from_str (body) -->\n",
        ),
    )
    .unwrap();
    let engine = ClaimLockEngine::new(dir.path().to_path_buf());
    let lock_rep = engine.lock(&default_prune_lock()).unwrap();
    assert_eq!(lock_rep.errors, Vec::new());

    // Act & Assert: `::` vs `.`, trait-omitted, and `[dep=...]` queries match in non-exact mode
    assert_eq!(
        engine
            .refs("src/env.rs#EnvVars.API_URL", false)
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        engine
            .refs("src/env.rs#nested::ImplName::from_str", false)
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        engine
            .refs("src/env.rs#nested.ImplName.from_str", false)
            .unwrap()
            .len(),
        1
    );
    assert!(target_matches_query(
        "src/env.rs#ImplName::FromStr::from_str",
        "src/env.rs",
        Some("ImplName.from_str"),
        false,
    ));
    assert!(!target_matches_query(
        "src/env.rs#mod_a::mod_b::func",
        "src/env.rs",
        Some("mod_a::func"),
        false,
    ));
    assert_eq!(
        engine.refs("src/env.rs#EnvVars.API_URL", true).unwrap(),
        Vec::new()
    );
}

#[test]
fn test_target_matches_query_strips_trailing_dep_filter_for_rust_and_java() {
    assert!(target_matches_query(
        "src/env.rs#ImplName::FromStr.from_str[dep=\"pubgrub\"]",
        "src/env.rs",
        Some("ImplName::from_str"),
        false,
    ));
    assert!(target_matches_query(
        "src/Gson.java#Gson.fromJson(Reader, Type)[dep=\"jackson\"]",
        "src/Gson.java",
        Some("Gson.fromJson(java.io.Reader, java.lang.reflect.Type)"),
        false,
    ));
    assert!(!target_matches_query(
        "src/env.rs#ImplName::FromStr.from_str[dep=\"pubgrub\"]",
        "src/env.rs",
        Some("ImplName::FromStr.from_str[dep=\"serde\"]"),
        false,
    ));
}
