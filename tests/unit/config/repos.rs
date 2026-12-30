use std::fs;

use tempfile::TempDir;

use super::*;
use crate::config::find_repo_root;
use crate::engine::{CheckOptions, ClaimLockEngine, ConfirmOptions, ConfirmScope, LockOptions};
use crate::models::{BindingStatus, IssueKind};
use crate::test_support::{init_git_repo, run_git};

#[test]
fn test_alias_validation_env_name_and_split_helper() {
    assert!(validate_repo_alias("ruff-action").is_ok());
    assert!(validate_repo_alias("api_v2.service").is_ok());
    assert!(validate_repo_alias("").is_err());
    assert!(validate_repo_alias("-bad").is_err());
    assert!(validate_repo_alias("bad/slash").is_err());
    assert!(validate_repo_alias("bad@at").is_err());

    assert_eq!(
        alias_env_var_name("ruff-action"),
        "CLAIMLOCK_REPO_RUFF_ACTION"
    );
    assert_eq!(alias_env_var_name("api.v2"), "CLAIMLOCK_REPO_API_V2");

    assert_eq!(
        split_repo_alias_path("@ruff-action/action.yml"),
        Some(("ruff-action", "action.yml"))
    );
    assert_eq!(
        split_repo_alias_path("@ruff-action"),
        Some(("ruff-action", ""))
    );
    assert_eq!(split_repo_alias_path("docs/readme.md"), None);
}

#[test]
fn test_multi_repo_mounts_lock_check_changed_only_refs_and_confirm() {
    // Arrange: two sibling git repos (`docs-repo` mounts `../api-repo` as `@api`)
    let workspace = TempDir::new().unwrap();
    let docs_repo = workspace.path().join("docs-repo");
    let api_repo = workspace.path().join("api-repo");
    fs::create_dir_all(&docs_repo).unwrap();
    fs::create_dir_all(&api_repo).unwrap();
    init_git_repo(&docs_repo);
    init_git_repo(&api_repo);

    fs::write(
        api_repo.join("action.yml"),
        "inputs:\n  args:\n    default: \"check\"\n",
    )
    .unwrap();
    run_git(&api_repo, &["add", "."]);
    run_git(&api_repo, &["commit", "-m", "initial api"]);

    fs::write(
        docs_repo.join(".claimlock.toml"),
        "[repos]\napi = \"../api-repo\"\n",
    )
    .unwrap();
    fs::write(
        docs_repo.join("README.md"),
        "Default args is check.\n<!-- claimlock: @api/action.yml#inputs.args.default (value) -->\n",
    )
    .unwrap();

    let engine = ClaimLockEngine::new(docs_repo.clone());
    let lock_rep = engine
        .lock(&LockOptions {
            prune: true,
            ..LockOptions::default()
        })
        .unwrap();
    assert_eq!(lock_rep.errors, Vec::new());
    assert_eq!(lock_rep.added.len(), 1);
    run_git(&docs_repo, &["add", "."]);
    run_git(&docs_repo, &["commit", "-m", "initial docs"]);

    // Act 1: clean check & refs on `@api` and `@api/action.yml#inputs.args`
    let clean = engine.check(&CheckOptions::default()).unwrap();
    assert!(!clean.failed);
    assert_eq!(clean.ok_count, 1);
    let refs_all = engine.refs("@api", false).unwrap();
    let refs_key = engine.refs("@api/action.yml#inputs.args", false).unwrap();
    assert_eq!(refs_all.len(), 1);
    assert_eq!(refs_all[0].status, BindingStatus::Ok);
    assert_eq!(refs_key, refs_all);

    // Act 2: mutate file inside sibling `@api` repo -> `--changed-only` detects cross-repo STALE
    fs::write(
        api_repo.join("action.yml"),
        "inputs:\n  args:\n    default: \"format\"\n",
    )
    .unwrap();
    let changed = engine
        .check(&CheckOptions {
            changed_only: true,
            ..CheckOptions::default()
        })
        .unwrap();
    assert!(changed.failed);
    assert_eq!(changed.issues.len(), 1);
    assert_eq!(changed.issues[0].kind, IssueKind::Stale);
    assert_eq!(
        changed.issues[0].target,
        "@api/action.yml#inputs.args.default"
    );

    // Act 3: confirm targeting `@api/action.yml#inputs.args.default`
    let conf = engine
        .confirm(&ConfirmOptions {
            scope: ConfirmScope::Source("README.md".to_owned()),
            target: Some("@api/action.yml#inputs.args.default".to_owned()),
        })
        .unwrap();
    assert_eq!(conf.errors, Vec::new());
    assert_eq!(conf.confirmed.len(), 1);
}

#[test]
fn test_multi_repo_mounts_reject_traversal_and_report_missing_mount() {
    // Arrange
    let workspace = TempDir::new().unwrap();
    let docs_repo = workspace.path().join("docs-repo");
    let api_repo = workspace.path().join("api-repo");
    fs::create_dir_all(&docs_repo).unwrap();
    fs::create_dir_all(&api_repo).unwrap();
    fs::write(
        docs_repo.join(".claimlock.toml"),
        "[repos]\napi = \"../api-repo\"\nmissing = \"../does-not-exist\"\n",
    )
    .unwrap();
    fs::write(
        docs_repo.join("BAD.md"),
        concat!(
            "Escape.\n<!-- claimlock: @api/../docs-repo/BAD.md (exists) -->\n",
            "Missing.\n<!-- claimlock: @missing/file.yml (exists) -->\n",
        ),
    )
    .unwrap();

    // Act
    let bad = ClaimLockEngine::new(docs_repo)
        .check(&CheckOptions {
            paths: vec!["BAD.md".to_owned()],
            ..CheckOptions::default()
        })
        .unwrap();

    // Assert
    assert!(bad.failed);
    assert!(
        bad.issues
            .iter()
            .any(|i| i.kind == IssueKind::InvalidTarget && i.source == "BAD.md")
    );
    assert!(
        bad.issues
            .iter()
            .any(|i| i.kind == IssueKind::Broken && i.target == "@missing/file.yml")
    );
}

#[test]
fn test_find_repo_root_walks_past_submodule_git_file_to_super_repo_lockfile() {
    // Arrange: super-repo with `claimlock.lock` + submodule (`.git` regular file) + standalone nested repo (`.git` dir)
    let dir = TempDir::new().unwrap();
    let super_root = dir.path().join("super");
    let sub_mod = super_root.join("repos/sub-action");
    let sub_nested = sub_mod.join("src");
    let standalone = super_root.join("vendor/standalone");
    fs::create_dir_all(&sub_nested).unwrap();
    fs::create_dir_all(standalone.join(".git")).unwrap();
    fs::write(super_root.join("claimlock.lock"), "version = 1\n").unwrap();
    fs::write(
        sub_mod.join(".git"),
        "gitdir: ../../.git/modules/sub-action\n",
    )
    .unwrap();

    // Act & Assert: submodule resolves to super-repo; standalone `.git` dir stays isolated
    assert_eq!(find_repo_root(&sub_nested), super_root);
    assert_eq!(find_repo_root(&sub_mod), super_root);
    assert_eq!(find_repo_root(&standalone), standalone);
}

#[test]
fn test_env_override_detailed_table_and_unmounted_at_scope_local_resolution() {
    // Arrange: sibling override repo, detailed `[repos.api]` table, and local `@scope/` dir
    let workspace = TempDir::new().unwrap();
    let docs_repo = workspace.path().join("docs-repo");
    let override_repo = workspace.path().join("override-api");
    fs::create_dir_all(docs_repo.join("@scope")).unwrap();
    fs::create_dir_all(&override_repo).unwrap();
    fs::write(docs_repo.join("@scope/local.py"), "LOCAL = 7\n").unwrap();
    fs::write(override_repo.join("cfg.py"), "PORT = 8080\n").unwrap();
    fs::write(
        docs_repo.join(".claimlock.toml"),
        "[repos.api]\npath = \"../missing-default\"\n",
    )
    .unwrap();
    fs::write(
        docs_repo.join("README.md"),
        "Local scope.\n<!-- claimlock: @scope/local.py#LOCAL (value) -->\n",
    )
    .unwrap();

    // Act 1: unmounted `@scope/...` still resolves locally inside `docs-repo`
    let engine = ClaimLockEngine::new(docs_repo.clone());
    let lock_rep = engine.lock(&LockOptions::default()).unwrap();
    assert_eq!(lock_rep.errors, Vec::new());
    assert_eq!(lock_rep.added.len(), 1);
    let check_rep = engine.check(&CheckOptions::default()).unwrap();
    assert!(!check_rep.failed);
    assert_eq!(check_rep.ok_count, 1);

    // Act 2: `CLAIMLOCK_REPO_API` overrides missing `[repos.api].path` to `override-api`
    let cfg = crate::config::load_config(&docs_repo).unwrap();
    let canon_docs = fs::canonicalize(&docs_repo).unwrap();
    let mounts = RepoMounts::from_config_with_env(&canon_docs, &cfg, |key| {
        (key == "CLAIMLOCK_REPO_API").then(|| override_repo.to_string_lossy().into_owned())
    })
    .unwrap();
    let canon_override = fs::canonicalize(&override_repo).unwrap();
    assert_eq!(
        mounts.get("api"),
        Some(&MountedRepoState::Ready(canon_override.clone()))
    );

    let (resolved, eff_root) = resolve_target_for_extraction_with_mounts(
        &canon_docs,
        &mounts,
        "@api/cfg.py",
        Some("PORT"),
        None,
    )
    .unwrap();
    assert_eq!(eff_root, canon_override);
    assert_eq!(resolved.rel_posix, "@api/cfg.py");
}

#[cfg(unix)]
#[test]
fn test_mounted_repo_rejects_symlink_escape_outside_mount_root() {
    use std::os::unix::fs::symlink;

    // Arrange: `@api` mount contains a symlink escaping into `../docs-repo/secret.txt`
    let workspace = TempDir::new().unwrap();
    let docs_repo = workspace.path().join("docs-repo");
    let api_repo = workspace.path().join("api-repo");
    fs::create_dir_all(&docs_repo).unwrap();
    fs::create_dir_all(&api_repo).unwrap();
    fs::write(docs_repo.join("secret.txt"), "top-secret\n").unwrap();
    symlink(docs_repo.join("secret.txt"), api_repo.join("escape.txt")).unwrap();
    fs::write(
        docs_repo.join(".claimlock.toml"),
        "[repos]\napi = \"../api-repo\"\n",
    )
    .unwrap();
    fs::write(
        docs_repo.join("README.md"),
        "Escape.\n<!-- claimlock: @api/escape.txt (exists) -->\n",
    )
    .unwrap();

    // Act & Assert: containment rejects the symlink escaping the mount root
    let rep = ClaimLockEngine::new(docs_repo)
        .check(&CheckOptions::default())
        .unwrap();
    assert!(rep.failed);
    assert_eq!(rep.issues.len(), 1);
    assert_eq!(rep.issues[0].kind, IssueKind::InvalidTarget);
}
