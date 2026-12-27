use std::fs;

use tempfile::TempDir;

use super::*;

#[test]
fn test_load_config_defaults_when_file_missing() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let expected = Config::default();

    // Act
    let cfg = load_config(dir.path()).unwrap();

    // Assert
    assert_eq!(cfg, expected);
    assert!(cfg.check.fail_on_orphan);
    assert!(cfg.check.fail_on_unlocked);
    assert!(cfg.scan.respect_gitignore);
}

#[test]
fn test_load_config_parses_overrides_and_rejects_invalid_toml() {
    // Arrange
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join(CONFIG_FILE_NAME),
        "[scan]\nexclude = [\"fixtures/**\"]\nrespect_gitignore = false\n[check]\nfail_on_orphan = false\n",
    )
    .unwrap();

    // Act
    let cfg = load_config(dir.path()).unwrap();

    // Assert
    assert_eq!(cfg.scan.exclude, vec!["fixtures/**".to_owned()]);
    assert!(!cfg.scan.respect_gitignore);
    assert!(!cfg.check.fail_on_orphan);
    assert!(cfg.check.fail_on_unlocked);

    // Arrange invalid TOML
    fs::write(dir.path().join(CONFIG_FILE_NAME), "not = [valid").unwrap();

    // Act
    let err = load_config(dir.path()).unwrap_err();

    // Assert
    assert!(matches!(err, ClaimLockError::Config(_)));
}

#[test]
fn test_find_repo_root_walks_up_to_git_or_config() {
    // Arrange
    let dir = TempDir::new().unwrap();
    fs::create_dir_all(dir.path().join(".git")).unwrap();
    let nested = dir.path().join("a/b/c");
    fs::create_dir_all(&nested).unwrap();

    // Act
    let root = find_repo_root(&nested);

    // Assert
    assert_eq!(root, dir.path());
}

#[test]
fn test_load_config_rejects_unknown_fields() {
    // Arrange
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join(CONFIG_FILE_NAME),
        "[check]\nfail_on_orphans = false\n",
    )
    .unwrap();

    // Act
    let err = load_config(dir.path()).unwrap_err();

    // Assert
    assert!(matches!(err, ClaimLockError::Config(_)));
}

#[test]
fn test_load_config_rejects_symlinks_and_zero_max_file_bytes() {
    // Arrange
    let outer = TempDir::new().unwrap();
    let repo = outer.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    let outside = outer.path().join("creds.txt");
    fs::write(&outside, "aws_secret_access_key = SUPER_SECRET\n").unwrap();

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&outside, repo.join(CONFIG_FILE_NAME)).unwrap();
        let err = load_config(&repo).unwrap_err();
        let msg = err.to_string();
        assert!(matches!(err, ClaimLockError::Config(_)));
        assert!(msg.contains("symlink"));
        assert!(!msg.contains("SUPER_SECRET"));
        fs::remove_file(repo.join(CONFIG_FILE_NAME)).unwrap();
    }

    fs::write(repo.join(CONFIG_FILE_NAME), "[scan]\nmax_file_bytes = 0\n").unwrap();
    let err = load_config(&repo).unwrap_err();
    assert!(matches!(err, ClaimLockError::Config(_)));

    fs::write(
        repo.join(CONFIG_FILE_NAME),
        format!("[scan]\nmax_file_bytes = {}\n", MAX_ALLOWED_FILE_BYTES + 1),
    )
    .unwrap();
    let cap_err = load_config(&repo).unwrap_err();
    assert!(matches!(cap_err, ClaimLockError::Config(_)));
}

#[test]
fn test_read_bounded_regular_string_enforces_limit() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let f = dir.path().join("data.txt");
    fs::write(&f, "0123456789").unwrap();

    // Act & Assert
    assert_eq!(
        read_bounded_regular_string(&f, 10).unwrap(),
        Some("0123456789".to_owned())
    );
    assert!(read_bounded_regular_string(&f, 9).is_err());
}

#[test]
fn test_find_repo_root_recognizes_lockfile_name() {
    // Arrange
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join(LOCKFILE_NAME), "version = 1\n").unwrap();
    let nested = dir.path().join("packages/svc/src");
    fs::create_dir_all(&nested).unwrap();

    // Act
    let root = find_repo_root(&nested);

    // Assert
    assert_eq!(root, dir.path());
}

#[cfg(unix)]
#[test]
fn test_open_regular_nofollow_rejects_symlinks_with_eloop() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let real_file = dir.path().join("real.txt");
    let link_file = dir.path().join("link.txt");
    fs::write(&real_file, "hello\n").unwrap();
    std::os::unix::fs::symlink(&real_file, &link_file).unwrap();

    // Act
    let ok = open_regular_nofollow(&real_file);
    let err = open_regular_nofollow(&link_file).unwrap_err();

    // Assert
    assert!(ok.is_ok());
    assert!(
        is_symlink_open_error(&err),
        "expected ELOOP symlink open error, got {err:?}"
    );
}

#[cfg(unix)]
pub(crate) fn create_fifo(path: &Path) {
    let status = std::process::Command::new("mkfifo")
        .arg(path)
        .status()
        .expect("mkfifo should run on Unix");
    assert!(status.success(), "mkfifo failed for {}", path.display());
}

#[cfg(unix)]
#[test]
fn test_open_regular_nofollow_and_bounded_read_reject_fifo_without_blocking() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let fifo = dir.path().join("meta.fifo");
    create_fifo(&fifo);

    // Act
    let opened = open_regular_nofollow(&fifo).unwrap();
    let meta = opened.metadata().unwrap();
    let err = read_bounded_regular_string(&fifo, 1024).unwrap_err();

    // Assert
    assert!(!meta.file_type().is_file());
    assert!(err.contains("not a regular file"));
}

#[test]
fn test_load_config_rejects_dotted_key_bomb_fast_and_bounds_toml_errors() {
    use std::fmt::Write as _;
    use std::time::{Duration, Instant};

    // Arrange
    let dir = TempDir::new().unwrap();
    let cfg_path = dir.path().join(CONFIG_FILE_NAME);
    let mut dotted_bomb = String::with_capacity(120 * 32);
    let suffix = ".a".repeat(10);
    for idx in 0..120 {
        writeln!(dotted_bomb, "k{idx}{suffix}=1").unwrap();
    }
    let huge_invalid = format!("key = \"{}", "x".repeat(256 * 1024));

    // Act
    fs::write(&cfg_path, &dotted_bomb).unwrap();
    let start = Instant::now();
    let bomb_err = load_config(dir.path()).unwrap_err();
    let elapsed = start.elapsed();

    fs::write(&cfg_path, &huge_invalid).unwrap();
    let invalid_err = load_config(dir.path()).unwrap_err();

    // Assert
    let bomb_msg = bomb_err.to_string();
    assert!(matches!(bomb_err, ClaimLockError::Config(_)));
    assert!(
        bomb_msg.contains("maximum complexity limit"),
        "unexpected config bomb error: {bomb_msg}"
    );
    assert!(
        elapsed < Duration::from_millis(100),
        "config dotted-key bomb took too long: {elapsed:?}"
    );

    let invalid_msg = invalid_err.to_string();
    assert!(matches!(invalid_err, ClaimLockError::Config(_)));
    assert!(
        invalid_msg.len() < 512,
        "config TOML error exceeded 512 bytes ({} bytes): {invalid_msg}",
        invalid_msg.len()
    );
    assert!(!invalid_msg.contains("^^^"));
    assert!(!invalid_msg.contains("xxxxxxxxxxxxxxxx"));
}

#[cfg(unix)]
#[test]
fn test_find_repo_root_detects_dangling_symlink_lockfile_from_subdir() {
    // Arrange (Pass 36 #20): repo with no `.git`, only dangling `claimlock.lock`
    let outer = TempDir::new().unwrap();
    let repo = outer.path().join("repo");
    let sub = repo.join("sub");
    fs::create_dir_all(&sub).unwrap();
    std::os::unix::fs::symlink(
        outer.path().join("nonexistent_lock"),
        repo.join(LOCKFILE_NAME),
    )
    .unwrap();

    // Act
    let found = find_repo_root(&sub);

    // Assert
    assert_eq!(found, repo);
}
