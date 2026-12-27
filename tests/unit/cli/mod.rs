use std::fs;

use serde_json::Value;
use tempfile::TempDir;

use super::*;
use crate::config::CONFIG_FILE_NAME;
use crate::lockfile::LOCKFILE_NAME;
use crate::test_support::{run_cli_capture, write_file};

fn setup_repo() -> TempDir {
    let dir = TempDir::new().unwrap();
    write_file(dir.path(), "src/app.py", "TOPIC = 'orders.v1'\n");
    write_file(
        dir.path(),
        "docs/guide.md",
        "Orders use v1 topic. <!-- claimlock: src/app.py#TOPIC (value) -->\n",
    );
    dir
}

#[test]
fn test_cli_check_lint_alias_lock_stale_warning_and_confirm() {
    // Arrange
    let dir = setup_repo();

    // Act: lint alias on UNLOCKED returns 1 with JSON schema
    let (code, out, _err) = run_cli_capture(dir.path(), &["lint", "--format", "json"]);
    let parsed: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(code, 1);
    assert_eq!(parsed["failed"], Value::Bool(true));
    assert_eq!(parsed["issues"][0]["kind"], "UNLOCKED");

    // Act: lock returns 0, then check returns 0
    let (code, _out, _err) = run_cli_capture(dir.path(), &["lock"]);
    assert_eq!(code, 0);
    let (code, out, _err) = run_cli_capture(dir.path(), &["check"]);
    assert_eq!(code, 0);
    assert!(out.contains("ok"));

    // Arrange: drift target -> STALE
    fs::write(dir.path().join("src/app.py"), "TOPIC = 'orders.v2'\n").unwrap();

    // Act: lock leaves STALE untouched, warns on stderr, returns 0
    let (code, _out, err) = run_cli_capture(dir.path(), &["lock"]);
    assert_eq!(code, 0);
    assert!(err.contains("STALE"));

    // Act: check text prints Claim:, Evidence:, and diff; exits 1
    let (code, out, _err) = run_cli_capture(dir.path(), &["check"]);
    assert_eq!(code, 1);
    assert!(out.contains("Claim:"));
    assert!(out.contains("Orders use v1 topic."));
    assert!(out.contains("Evidence:"));
    assert!(out.contains("+'orders.v2'"));

    // Act: confirm without source or --all exits 2
    let (code, _out, err) = run_cli_capture(dir.path(), &["confirm"]);
    assert_eq!(code, 2);
    assert_ne!(err, "");

    // Act: confirm with source updates STALE, prints diff, exits 0
    let (code, out, _err) = run_cli_capture(dir.path(), &["confirm", "docs/guide.md"]);
    assert_eq!(code, 0);
    assert!(out.contains("+'orders.v2'"));

    let (code, _out, _err) = run_cli_capture(dir.path(), &["check"]);
    assert_eq!(code, 0);
}

#[test]
fn test_cli_lock_broken_exits_1_and_refs_status_outputs() {
    // Arrange
    let dir = setup_repo();
    let (code, _, _) = run_cli_capture(dir.path(), &["lock"]);
    assert_eq!(code, 0);

    // Act: refs & status in both text and JSON
    let (code, out, _) = run_cli_capture(dir.path(), &["refs", "src/app.py", "--format", "json"]);
    assert_eq!(code, 0);
    let refs_json: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(refs_json.as_array().unwrap().len(), 1);
    assert_eq!(refs_json[0]["status"], "OK");

    let (code, out, _) = run_cli_capture(dir.path(), &["status", "--format", "json"]);
    assert_eq!(code, 0);
    let status_json: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(status_json["counts"]["OK"], 1);

    let (code, out, _) = run_cli_capture(dir.path(), &["status"]);
    assert_eq!(code, 0);
    assert!(out.contains("docs/guide.md"));

    // Arrange: add broken directive
    fs::write(
        dir.path().join("docs/broken.md"),
        "Bad. <!-- claimlock: src/app.py#missing (body) -->\n",
    )
    .unwrap();

    // Act: lock aborts atomically with exit code 1
    let (code, _, err) = run_cli_capture(dir.path(), &["lock"]);
    assert_eq!(code, 1);
    assert!(err.contains("BROKEN"));
}

#[test]
fn test_cli_init_creates_files_skill_and_never_clobbers_existing() {
    // Arrange
    let dir = TempDir::new().unwrap();

    // Act: init with --agent-skill
    let (code, out, _err) = run_cli_capture(
        dir.path(),
        &["init", "--agent-skill", ".agents/skills/claimlock"],
    );

    // Assert
    assert_eq!(code, 0);
    assert!(dir.path().join(CONFIG_FILE_NAME).is_file());
    assert!(dir.path().join(LOCKFILE_NAME).is_file());
    let skill_path = dir.path().join(".agents/skills/claimlock/SKILL.md");
    assert!(skill_path.is_file());
    let skill_body = fs::read_to_string(&skill_path).unwrap();
    assert!(skill_body.contains("claimlock refs"));
    assert!(skill_body.contains("claimlock confirm"));
    assert!(out.contains("claimlock-check"));
    assert!(out.contains("GitHub Actions"));

    // Arrange: customize .claimlock.toml and re-run init -> must NOT clobber
    fs::write(dir.path().join(CONFIG_FILE_NAME), "# custom config\n").unwrap();
    let (code, _, _) = run_cli_capture(dir.path(), &["init"]);
    assert_eq!(code, 0);
    assert_eq!(
        fs::read_to_string(dir.path().join(CONFIG_FILE_NAME)).unwrap(),
        "# custom config\n"
    );
}

#[test]
fn test_cli_init_installs_onboard_skill_and_never_clobbers_existing() {
    // Arrange
    let dir = TempDir::new().unwrap();

    // Act: init with default --onboard-skill path
    let (code, out, _err) = run_cli_capture(dir.path(), &["init", "--onboard-skill"]);

    // Assert
    assert_eq!(code, 0);
    let onboard_path = dir.path().join(".agents/skills/claimlock-onboard/SKILL.md");
    assert!(onboard_path.is_file());
    assert!(out.contains("created .agents/skills/claimlock-onboard/SKILL.md"));
    let body = fs::read_to_string(&onboard_path).unwrap();
    assert!(body.contains("name: claimlock-onboard"));
    assert!(body.contains("claimlock lock --dry-run"));
    assert!(body.contains("claimlock check --strict"));

    // Arrange: customize SKILL.md and re-run init --onboard-skill -> must NOT clobber
    fs::write(&onboard_path, "# custom onboard skill\n").unwrap();
    let (code, out, _err) = run_cli_capture(dir.path(), &["init", "--onboard-skill"]);
    assert_eq!(code, 0);
    assert!(out.contains("kept existing .agents/skills/claimlock-onboard/SKILL.md"));
    assert_eq!(
        fs::read_to_string(&onboard_path).unwrap(),
        "# custom onboard skill\n"
    );
}

#[test]
fn test_cli_exit_code_2_on_invalid_config_lockfile_and_args() {
    // Arrange
    let dir = TempDir::new().unwrap();

    // Invalid CLI flag
    let (code, _, err) = run_cli_capture(dir.path(), &["check", "--nonexistent-flag"]);
    assert_eq!(code, 2);
    assert_ne!(err, "");

    // Invalid config
    fs::write(dir.path().join(CONFIG_FILE_NAME), "bad = [toml").unwrap();
    let (code, _, err) = run_cli_capture(dir.path(), &["check"]);
    assert_eq!(code, 2);
    assert!(err.contains("configuration error"));

    // Fix config, corrupt lockfile
    fs::remove_file(dir.path().join(CONFIG_FILE_NAME)).unwrap();
    fs::write(dir.path().join(LOCKFILE_NAME), "version = 99\n").unwrap();
    let (code, _, err) = run_cli_capture(dir.path(), &["check"]);
    assert_eq!(code, 2);
    assert!(err.contains("lockfile error"));
}

#[test]
fn test_cli_subdirectory_cwd_conflicting_flags_and_id_in_outputs() {
    // Arrange
    let dir = setup_repo();
    fs::write(
        dir.path().join("docs/guide.md"),
        "Orders use v1 topic. <!-- claimlock: src/app.py#TOPIC (value) id=primary -->\n",
    )
    .unwrap();
    fs::write(dir.path().join(CONFIG_FILE_NAME), "").unwrap();
    let docs_dir = dir.path().join("docs");

    // Act: lock from repo root includes id=primary in text output
    let (code, lock_out, _) = run_cli_capture(dir.path(), &["lock"]);
    assert_eq!(code, 0);
    assert!(lock_out.contains("id=primary"));

    // Act: refs & status include id=primary, and refs works from subdirectory cwd
    let (code, refs_out, _) = run_cli_capture(&docs_dir, &["refs", "../src/app.py"]);
    assert_eq!(code, 0);
    assert!(refs_out.contains("id=primary"));
    let (code, status_out, _) = run_cli_capture(&docs_dir, &["status"]);
    assert_eq!(code, 0);
    assert!(status_out.contains("id=primary"));

    // Drift target -> STALE
    fs::write(dir.path().join("src/app.py"), "TOPIC = 'orders.v2'\n").unwrap();

    // Act: check from docs/ cwd with relative `guide.md` and `../src/app.py` MUST detect STALE
    let (code, out1, _) = run_cli_capture(&docs_dir, &["check", "guide.md"]);
    assert_eq!(code, 1);
    assert!(out1.contains("[STALE]"));
    let (code, out2, _) = run_cli_capture(&docs_dir, &["check", "../src/app.py"]);
    assert_eq!(code, 1);
    assert!(out2.contains("[STALE]"));

    // Act: conflicting flags exit 2
    let (code, _, _) =
        run_cli_capture(dir.path(), &["check", "--changed-only", "--base", "HEAD~1"]);
    assert_eq!(code, 2);
    let (code, _, _) = run_cli_capture(dir.path(), &["confirm", "docs/guide.md", "--all"]);
    assert_eq!(code, 2);

    // Act: confirm from docs/ subdir with relative path updates STALE and prints id=primary
    let (code, conf_out, _) = run_cli_capture(&docs_dir, &["confirm", "guide.md"]);
    assert_eq!(code, 0);
    assert!(conf_out.contains("id=primary"));
}

#[cfg(unix)]
#[test]
fn test_cli_init_rejects_dangling_symlinks_for_config_and_skill() {
    // Arrange: dangling .claimlock.toml -> outside path
    let outer = TempDir::new().unwrap();
    let repo = outer.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    let outside_cfg = outer.path().join("pwned.toml");
    std::os::unix::fs::symlink(&outside_cfg, repo.join(CONFIG_FILE_NAME)).unwrap();

    // Act
    let (code, _, err) = run_cli_capture(&repo, &["init"]);

    // Assert
    assert_eq!(code, 2);
    assert!(err.contains("symlink"));
    assert!(!outside_cfg.exists());

    // Arrange: valid config, dangling SKILL.md -> outside path
    fs::remove_file(repo.join(CONFIG_FILE_NAME)).unwrap();
    let skill_dir = repo.join(".agents/skills/claimlock");
    fs::create_dir_all(&skill_dir).unwrap();
    let outside_skill = outer.path().join("pwned_skill.md");
    std::os::unix::fs::symlink(&outside_skill, skill_dir.join("SKILL.md")).unwrap();

    // Act
    let (code, _, err) = run_cli_capture(&repo, &["init", "--agent-skill"]);

    // Assert
    assert_eq!(code, 2);
    assert!(err.contains("symlink"));
    assert!(!outside_skill.exists());
}

#[test]
fn test_cli_init_subdir_cwd_resolves_skill_paths() {
    // Arrange: repo with .claimlock.toml at root and nested docs/ working directory
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join(CONFIG_FILE_NAME), "").unwrap();
    let docs_dir = dir.path().join("docs");
    fs::create_dir_all(&docs_dir).unwrap();

    // Act: bare --agent-skill resolves to repo-root default; explicit ./my-skill resolves relative to cwd
    let (code, out1, err1) = run_cli_capture(
        &docs_dir,
        &["init", "--agent-skill", "--onboard-skill", "./my-onboard"],
    );
    assert_eq!(code, 0, "stderr: {err1}");
    assert!(out1.contains("created .agents/skills/claimlock/SKILL.md"));
    assert!(out1.contains("created docs/my-onboard/SKILL.md"));
    assert!(
        dir.path()
            .join(".agents/skills/claimlock/SKILL.md")
            .is_file()
    );
    assert!(dir.path().join("docs/my-onboard/SKILL.md").is_file());

    // Act: --agent-skill=./custom=syntax also resolves relative to cwd
    let (code, out2, err2) = run_cli_capture(&docs_dir, &["init", "--agent-skill=./custom-agent"]);
    assert_eq!(code, 0, "stderr: {err2}");
    assert!(out2.contains("created docs/custom-agent/SKILL.md"));
    assert!(dir.path().join("docs/custom-agent/SKILL.md").is_file());

    // Act: empty explicit --agent-skill "" fails with exit 2
    let (code, _, _) = run_cli_capture(&docs_dir, &["init", "--agent-skill", ""]);
    assert_eq!(code, 2);
}

#[test]
fn test_cli_check_policy_flags_and_non_clone_arg_iterator() {
    struct NonCloneArg(&'static str);
    impl From<NonCloneArg> for OsString {
        fn from(value: NonCloneArg) -> Self {
            Self::from(value.0)
        }
    }

    // Arrange: unlocked repo -> --no-fail-unlocked exits 0 even without .claimlock.toml
    let dir = setup_repo();
    let mut out = Vec::new();
    let mut err = Vec::new();
    let args = [
        NonCloneArg("claimlock"),
        NonCloneArg("check"),
        NonCloneArg("--no-fail-unlocked"),
    ];
    let code = run_cli(args, dir.path(), &mut out, &mut err);
    assert_eq!(code, 0, "stderr: {}", String::from_utf8_lossy(&err));

    // Lock, then remove directive -> ORPHAN; --no-fail-orphan exits 0, default exits 1
    let (lock_code, _, _) = run_cli_capture(dir.path(), &["lock"]);
    assert_eq!(lock_code, 0);
    fs::write(dir.path().join("docs/guide.md"), "No directives.\n").unwrap();

    let (fail_code, _, _) = run_cli_capture(dir.path(), &["check"]);
    assert_eq!(fail_code, 1);
    let (ok_code, _, _) = run_cli_capture(dir.path(), &["check", "--no-fail-orphan"]);
    assert_eq!(ok_code, 0);
}

#[test]
fn test_cli_json_errors_on_exit_2_strict_conflicts_and_init_json() {
    // Arrange
    let dir = TempDir::new().unwrap();

    // Act: init --format json creates then keeps files with structured JSON
    let (code, out1, err1) = run_cli_capture(dir.path(), &["init", "--format", "json"]);
    assert_eq!(code, 0);
    assert_eq!(err1, "");
    let init1: Value = serde_json::from_str(&out1).unwrap();
    assert_eq!(init1["entries"][0]["path"], CONFIG_FILE_NAME);
    assert_eq!(init1["entries"][0]["action"], "created");
    assert_eq!(init1["entries"][1]["path"], LOCKFILE_NAME);
    assert_eq!(init1["entries"][1]["action"], "created");

    let (code, out2, _) = run_cli_capture(dir.path(), &["init", "--format=json"]);
    assert_eq!(code, 0);
    let init2: Value = serde_json::from_str(&out2).unwrap();
    assert_eq!(init2["entries"][0]["action"], "kept");
    assert_eq!(init2["entries"][1]["action"], "kept");

    // Act: --strict conflicts with --no-fail-orphan and --no-fail-unlocked -> JSON USAGE_ERROR
    let (code, out, err) = run_cli_capture(
        dir.path(),
        &["check", "--strict", "--no-fail-orphan", "--format", "json"],
    );
    assert_eq!(code, 2);
    assert_eq!(err, "");
    let conflict_json: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(conflict_json["error"]["code"], "USAGE_ERROR");

    let (code, _, _) = run_cli_capture(dir.path(), &["check", "--strict", "--no-fail-unlocked"]);
    assert_eq!(code, 2);

    // Act: corrupt config with --format json -> JSON CONFIG_ERROR on stdout
    fs::write(dir.path().join(CONFIG_FILE_NAME), "bad = [toml").unwrap();
    let (code, out, err) = run_cli_capture(dir.path(), &["check", "--format", "json"]);
    assert_eq!(code, 2);
    assert_eq!(err, "");
    let cfg_err: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(cfg_err["error"]["code"], "CONFIG_ERROR");

    // Act: corrupt lockfile with --format=json -> JSON LOCKFILE_ERROR on stdout
    fs::remove_file(dir.path().join(CONFIG_FILE_NAME)).unwrap();
    fs::write(dir.path().join(LOCKFILE_NAME), "version = 99\n").unwrap();
    let (code, out, err) = run_cli_capture(dir.path(), &["status", "--format=json"]);
    assert_eq!(code, 2);
    assert_eq!(err, "");
    let lock_err: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(lock_err["error"]["code"], "LOCKFILE_ERROR");
}

#[test]
fn test_cli_help_and_version_return_exit_0_on_stdout() {
    // Arrange
    let dir = TempDir::new().unwrap();

    // Act
    let (help_code, help_out, help_err) = run_cli_capture(dir.path(), &["--help"]);
    let (ver_code, ver_out, ver_err) = run_cli_capture(dir.path(), &["--version"]);

    // Assert
    assert_eq!(help_code, 0);
    assert_eq!(help_err, "");
    assert!(help_out.contains("Usage: claimlock"));
    assert_eq!(ver_code, 0);
    assert_eq!(ver_err, "");
    assert!(ver_out.contains(env!("CARGO_PKG_VERSION")));
}
