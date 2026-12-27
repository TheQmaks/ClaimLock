use tempfile::TempDir;

use super::*;
use crate::models::IssueKind;

#[test]
fn test_engine_init_creates_then_keeps_files() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let engine = ClaimLockEngine::new(dir.path().to_path_buf());
    let opts = InitOptions {
        agent_skill: Some(SkillInstallPath::Default),
        onboard_skill: None,
    };

    // Act
    let first = engine.init(&opts).unwrap();
    let second = engine.init(&opts).unwrap();

    // Assert
    assert_eq!(first.entries.len(), 3);
    assert!(
        first
            .entries
            .iter()
            .all(|e| e.action == InitAction::Created)
    );
    assert_eq!(second.entries.len(), 3);
    assert!(second.entries.iter().all(|e| e.action == InitAction::Kept));
}

#[test]
fn test_engine_init_with_subdir_cwd_resolves_custom_vs_default_skill_paths() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let docs_dir = dir.path().join("docs");
    fs::create_dir_all(&docs_dir).unwrap();
    let engine = ClaimLockEngine::with_cwd(dir.path().to_path_buf(), docs_dir);

    // Act
    let rep = engine
        .init(&InitOptions {
            agent_skill: Some(SkillInstallPath::Default),
            onboard_skill: Some(SkillInstallPath::Custom("./my-onboard".to_owned())),
        })
        .unwrap();

    // Assert
    assert!(
        dir.path()
            .join(".agents/skills/claimlock/SKILL.md")
            .is_file()
    );
    assert!(dir.path().join("docs/my-onboard/SKILL.md").is_file());
    assert!(
        rep.entries
            .iter()
            .any(|e| e.path == ".agents/skills/claimlock/SKILL.md")
    );
    assert!(
        rep.entries
            .iter()
            .any(|e| e.path == "docs/my-onboard/SKILL.md")
    );

    // Empty custom skill path must be rejected
    let empty_err = engine
        .init(&InitOptions {
            agent_skill: Some(SkillInstallPath::Custom(String::new())),
            onboard_skill: None,
        })
        .unwrap_err();
    assert!(matches!(
        empty_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::InvalidTarget,
            ..
        }
    ));
}

#[cfg(unix)]
#[test]
fn test_engine_init_rejects_symlinked_lockfile() {
    // Arrange: dangling and existing symlinks for claimlock.lock must both fail closed
    let outer = TempDir::new().unwrap();
    let repo = outer.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    let outside_lock = outer.path().join("outside.lock");
    std::os::unix::fs::symlink(&outside_lock, repo.join(LOCKFILE_NAME)).unwrap();
    let engine = ClaimLockEngine::new(repo);

    // Act: dangling symlink
    let dangling_err = engine.init(&InitOptions::default()).unwrap_err();

    // Assert
    assert!(matches!(
        dangling_err,
        ClaimLockError::Lockfile(ref msg) if msg.contains("symlink")
    ));
    assert!(!outside_lock.exists());

    // Act: symlink pointing to an existing file
    fs::write(&outside_lock, "original\n").unwrap();
    let existing_err = engine.init(&InitOptions::default()).unwrap_err();

    // Assert
    assert!(matches!(
        existing_err,
        ClaimLockError::Lockfile(ref msg) if msg.contains("symlink")
    ));
    assert_eq!(fs::read_to_string(&outside_lock).unwrap(), "original\n");
}

#[test]
fn test_engine_init_rejects_directories_at_metadata_and_skill_paths() {
    // Arrange (Pass 36 #19): directories at `.claimlock.toml`, `claimlock.lock`, or `SKILL.md`
    let dir1 = TempDir::new().unwrap();
    fs::create_dir_all(dir1.path().join(CONFIG_FILE_NAME)).unwrap();
    let err_cfg = ClaimLockEngine::new(dir1.path().to_path_buf())
        .init(&InitOptions::default())
        .unwrap_err();
    assert!(matches!(err_cfg, ClaimLockError::Config(_)), "{err_cfg:?}");

    let dir2 = TempDir::new().unwrap();
    fs::create_dir_all(dir2.path().join(LOCKFILE_NAME)).unwrap();
    let err_lock = ClaimLockEngine::new(dir2.path().to_path_buf())
        .init(&InitOptions::default())
        .unwrap_err();
    assert!(
        matches!(err_lock, ClaimLockError::Lockfile(_)),
        "{err_lock:?}"
    );

    let dir3 = TempDir::new().unwrap();
    fs::create_dir_all(dir3.path().join(".agents/skills/claimlock/SKILL.md")).unwrap();
    let err_skill = ClaimLockEngine::new(dir3.path().to_path_buf())
        .init(&InitOptions {
            agent_skill: Some(SkillInstallPath::Default),
            onboard_skill: None,
        })
        .unwrap_err();
    assert!(
        matches!(err_skill, ClaimLockError::Config(ref msg) if msg.contains("not a regular file")),
        "{err_skill:?}"
    );
}

#[cfg(unix)]
#[test]
fn test_engine_init_preserves_unix_backslash_in_custom_skill_dir() {
    // Arrange (Pass 36 #19): `--agent-skill 'a\b'` on Unix must not rewrite `\` to `/`
    let dir = TempDir::new().unwrap();
    let engine = ClaimLockEngine::new(dir.path().to_path_buf());

    // Act
    let rep = engine
        .init(&InitOptions {
            agent_skill: Some(SkillInstallPath::Custom(r"a\b".to_owned())),
            onboard_skill: None,
        })
        .unwrap();

    // Assert
    assert!(dir.path().join(r"a\b").join("SKILL.md").is_file());
    assert!(!dir.path().join("a").join("b").exists());
    assert!(rep.entries.iter().any(|e| e.path == r"a\b/SKILL.md"));
}

#[cfg(unix)]
#[test]
fn test_engine_init_rejects_leaf_symlink_for_agent_and_onboard_skills() {
    // Arrange (Pass 37 #2): dangling & existing leaf symlinks at skill SKILL.md must fail closed
    let dir = TempDir::new().unwrap();
    let skill_dir = dir.path().join(".agents/skills/claimlock");
    let onboard_dir = dir.path().join(".agents/skills/claimlock-onboard");
    fs::create_dir_all(&skill_dir).unwrap();
    fs::create_dir_all(&onboard_dir).unwrap();
    let pwned = dir.path().join("pwned.md");
    let pwned_onboard = dir.path().join("pwned_onboard.md");
    let readme = dir.path().join("README.md");
    fs::write(&readme, "original\n").unwrap();
    std::os::unix::fs::symlink("../../../pwned.md", skill_dir.join("SKILL.md")).unwrap();
    std::os::unix::fs::symlink("../../../pwned_onboard.md", onboard_dir.join("SKILL.md")).unwrap();
    let engine = ClaimLockEngine::new(dir.path().to_path_buf());

    // Act & Assert: dangling symlink refused and target never created
    let err_dangling = engine
        .init(&InitOptions {
            agent_skill: Some(SkillInstallPath::Default),
            onboard_skill: None,
        })
        .unwrap_err();
    assert!(
        matches!(err_dangling, ClaimLockError::Config(ref msg) if msg.contains("symlink")),
        "{err_dangling:?}"
    );
    assert!(!pwned.exists());

    let err_onboard = engine
        .init(&InitOptions {
            agent_skill: None,
            onboard_skill: Some(SkillInstallPath::Default),
        })
        .unwrap_err();
    assert!(
        matches!(err_onboard, ClaimLockError::Config(ref msg) if msg.contains("symlink")),
        "{err_onboard:?}"
    );
    assert!(!pwned_onboard.exists());

    // Act & Assert: symlink pointing to existing file also refused (not silently kept)
    fs::remove_file(skill_dir.join("SKILL.md")).unwrap();
    std::os::unix::fs::symlink("../../../README.md", skill_dir.join("SKILL.md")).unwrap();
    let err_existing = engine
        .init(&InitOptions {
            agent_skill: Some(SkillInstallPath::Default),
            onboard_skill: None,
        })
        .unwrap_err();
    assert!(
        matches!(err_existing, ClaimLockError::Config(ref msg) if msg.contains("symlink")),
        "{err_existing:?}"
    );
    assert_eq!(fs::read_to_string(&readme).unwrap(), "original\n");
}
