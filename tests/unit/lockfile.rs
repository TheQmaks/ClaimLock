use std::fs;

use tempfile::TempDir;

use super::*;
use crate::models::SliceKind;

#[test]
fn test_load_lockfile_missing_returns_empty_v1() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let expected = Lockfile::default();

    // Act
    let loaded = load_lockfile(dir.path()).unwrap();

    // Assert
    assert_eq!(loaded, expected);
}

#[test]
fn test_save_and_load_lockfile_roundtrip_sorted_and_omits_optional_defaults() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let b_zeta = Binding {
        source: "z.md".into(),
        target: "src/z.py#run".into(),
        slice: SliceKind::Exists,
        sig: "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
        snapshot: None,
        snapshot_truncated: false,
        id: String::new(),
    };
    let b_alpha_alt = Binding {
        source: "a.md".into(),
        target: "src/a.py#fn".into(),
        slice: SliceKind::Deps,
        sig: "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".into(),
        snapshot: Some("import:boto3\ncall:*.send".into()),
        snapshot_truncated: true,
        id: "alt".into(),
    };
    let b_alpha_default = Binding {
        source: "a.md".into(),
        target: "src/a.py#fn".into(),
        slice: SliceKind::Body,
        sig: "sha256:cccccccccccccccccccccccccccccccc".into(),
        snapshot: Some("def fn(): pass".into()),
        snapshot_truncated: false,
        id: String::new(),
    };
    let mut lock = Lockfile::default();
    assert_eq!(lock.version(), LOCKFILE_VERSION);
    for b in [b_zeta, b_alpha_alt, b_alpha_default] {
        lock.insert_binding(b.key(), b);
    }
    assert_eq!(lock.bindings().len(), 3);

    // Act
    save_lockfile(dir.path(), &lock).unwrap();
    let raw = fs::read_to_string(dir.path().join(LOCKFILE_NAME)).unwrap();
    let reloaded = load_lockfile(dir.path()).unwrap();

    // Assert
    assert_eq!(reloaded, lock);
    assert_eq!(reloaded.version(), LOCKFILE_VERSION);
    assert_eq!(reloaded.bindings().len(), 3);
    assert!(!raw.contains('\r'));
    let pos_body = raw.find("slice = \"body\"").unwrap();
    let pos_deps = raw.find("slice = \"deps\"").unwrap();
    let pos_exists = raw.find("slice = \"exists\"").unwrap();
    assert!(pos_body < pos_deps && pos_deps < pos_exists);
    assert!(raw.contains("id = \"alt\""));
    assert!(raw.contains("snapshot_truncated = true"));
    assert!(!raw.contains("snapshot_truncated = false"));
    assert!(!raw.contains("id = \"\""));
    let entries: Vec<_> = fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
        .collect();
    assert_eq!(entries, vec![LOCKFILE_NAME.to_owned()]);
}

#[test]
fn test_load_lockfile_rejects_bad_version_corrupt_toml_and_duplicates() {
    // Arrange
    let dir = TempDir::new().unwrap();

    // Unsupported version
    fs::write(dir.path().join(LOCKFILE_NAME), "version = 2\n").unwrap();
    assert!(matches!(
        load_lockfile(dir.path()),
        Err(ClaimLockError::Lockfile(_))
    ));

    // Corrupt TOML
    fs::write(dir.path().join(LOCKFILE_NAME), "version = [bad").unwrap();
    assert!(matches!(
        load_lockfile(dir.path()),
        Err(ClaimLockError::Lockfile(_))
    ));

    // Invalid slice
    fs::write(
        dir.path().join(LOCKFILE_NAME),
        "version = 1\n[[bindings]]\nsource = \"a.md\"\ntarget = \"a.py\"\nslice = \"nope\"\nsig = \"sha256:0\"\n",
    )
    .unwrap();
    assert!(matches!(
        load_lockfile(dir.path()),
        Err(ClaimLockError::Lockfile(_))
    ));

    // Duplicate binding key
    fs::write(
        dir.path().join(LOCKFILE_NAME),
        concat!(
            "version = 1\n",
            "[[bindings]]\nsource = \"a.md\"\ntarget = \"a.py\"\nslice = \"body\"\nsig = \"sha256:1\"\n",
            "[[bindings]]\nsource = \"a.md\"\ntarget = \"a.py\"\nslice = \"body\"\nsig = \"sha256:2\"\n",
        ),
    )
    .unwrap();
    assert!(matches!(
        load_lockfile(dir.path()),
        Err(ClaimLockError::Lockfile(_))
    ));
}

#[test]
fn test_lockfile_rejects_unknown_fields_symlinks_and_writes_readable_mode() {
    // Arrange: unknown field in lockfile
    let outer = TempDir::new().unwrap();
    let repo = outer.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    fs::write(
        repo.join(LOCKFILE_NAME),
        "version = 1\nunknown_key = true\n",
    )
    .unwrap();

    // Act & Assert: unknown field rejected
    assert!(matches!(
        load_lockfile(&repo),
        Err(ClaimLockError::Lockfile(_))
    ));
    fs::remove_file(repo.join(LOCKFILE_NAME)).unwrap();

    // Act & Assert: new lockfile inherits process umask (matching a regular newly created file)
    save_lockfile(&repo, &Lockfile::default()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let sibling = repo.join("umask_reference.txt");
        let _ = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&sibling)
            .unwrap();
        let expected_mode = fs::metadata(&sibling).unwrap().permissions().mode() & 0o777;
        let mode = fs::metadata(repo.join(LOCKFILE_NAME))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, expected_mode);
        fs::remove_file(&sibling).unwrap();
    }

    // Arrange: replace with symlink to external file -> both load and save must fail
    #[cfg(unix)]
    {
        let outside = outer.path().join("secret.txt");
        fs::write(&outside, "SECRET_TOKEN = 123\n").unwrap();
        fs::remove_file(repo.join(LOCKFILE_NAME)).unwrap();
        std::os::unix::fs::symlink(&outside, repo.join(LOCKFILE_NAME)).unwrap();

        let load_err = load_lockfile(&repo).unwrap_err();
        assert!(matches!(load_err, ClaimLockError::Lockfile(_)));
        assert!(!load_err.to_string().contains("SECRET_TOKEN"));

        let save_err = save_lockfile(&repo, &Lockfile::default()).unwrap_err();
        assert!(matches!(save_err, ClaimLockError::Lockfile(_)));
    }
}

#[test]
fn test_save_lockfile_strips_snapshot_for_exists_slice_via_borrowed_serializer() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let mut lock = Lockfile::default();
    let binding = Binding {
        source: "README.md".into(),
        target: "Dockerfile".into(),
        slice: SliceKind::Exists,
        sig: "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
        snapshot: Some("should-not-be-serialized".into()),
        snapshot_truncated: true,
        id: String::new(),
    };
    lock.insert_binding(binding.key(), binding);

    // Act
    save_lockfile(dir.path(), &lock).unwrap();
    let raw = fs::read_to_string(dir.path().join(LOCKFILE_NAME)).unwrap();
    let reloaded = load_lockfile(dir.path()).unwrap();

    // Assert
    assert!(!raw.contains("should-not-be-serialized"));
    assert!(!raw.contains("snapshot_truncated"));
    let saved = reloaded.sorted_bindings()[0];
    assert_eq!(saved.snapshot, None);
    assert!(!saved.snapshot_truncated);
}

#[test]
fn test_load_lockfile_rejects_empty_source_target_or_sig() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let expected = "lockfile error: lockfile binding has empty source, target, or sig";
    let cases = [
        "version = 1\n[[bindings]]\nsource = \"\"\ntarget = \"a.py\"\nslice = \"body\"\nsig = \"sha256:1\"\n",
        "version = 1\n[[bindings]]\nsource = \"a.md\"\ntarget = \"\"\nslice = \"body\"\nsig = \"sha256:1\"\n",
        "version = 1\n[[bindings]]\nsource = \"a.md\"\ntarget = \"a.py\"\nslice = \"body\"\nsig = \"\"\n",
    ];

    // Act
    let actual = cases.map(|raw| {
        fs::write(dir.path().join(LOCKFILE_NAME), raw).unwrap();
        load_lockfile(dir.path()).unwrap_err().to_string()
    });

    // Assert
    assert_eq!(actual, [expected, expected, expected]);
}

#[test]
fn test_lockfile_refuses_directory_on_load_and_save() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let lock_path = dir.path().join(LOCKFILE_NAME);
    fs::create_dir(&lock_path).unwrap();
    let expected_load = format!(
        "lockfile error: failed to read {}: path is not a regular file",
        lock_path.display()
    );
    let expected_save = format!(
        "lockfile error: refusing to overwrite non-regular file {}",
        lock_path.display()
    );

    // Act
    let load_err = load_lockfile(dir.path()).unwrap_err().to_string();
    let save_err = save_lockfile(dir.path(), &Lockfile::default())
        .unwrap_err()
        .to_string();

    // Assert
    assert_eq!(load_err, expected_load);
    assert_eq!(save_err, expected_save);
    assert!(lock_path.is_dir());
}

#[cfg(unix)]
#[test]
fn test_save_lockfile_preserves_existing_unix_permissions() {
    use std::os::unix::fs::PermissionsExt;

    // Arrange
    let dir = TempDir::new().unwrap();
    let lock_path = dir.path().join(LOCKFILE_NAME);
    save_lockfile(dir.path(), &Lockfile::default()).unwrap();

    let mut updated = Lockfile::default();
    let binding = Binding {
        source: "docs/a.md".to_owned(),
        target: "src/a.py#X".to_owned(),
        slice: SliceKind::Value,
        sig: "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_owned(),
        snapshot: Some("1".to_owned()),
        snapshot_truncated: false,
        id: String::new(),
    };
    updated.insert_binding(binding.key(), binding);

    // Act & Assert: 0o640 preserved across atomic rewrite
    fs::set_permissions(&lock_path, fs::Permissions::from_mode(0o640)).unwrap();
    save_lockfile(dir.path(), &updated).unwrap();
    let mode_640 = fs::metadata(&lock_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode_640, 0o640);
    assert_eq!(load_lockfile(dir.path()).unwrap(), updated);

    // Act & Assert: 0o600 preserved across atomic rewrite
    fs::set_permissions(&lock_path, fs::Permissions::from_mode(0o600)).unwrap();
    save_lockfile(dir.path(), &Lockfile::default()).unwrap();
    let mode_600 = fs::metadata(&lock_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode_600, 0o600);
    assert_eq!(load_lockfile(dir.path()).unwrap(), Lockfile::default());
}

#[cfg(unix)]
#[test]
fn test_save_lockfile_respects_process_umask_for_new_files_and_preserves_0600() {
    use std::os::unix::fs::PermissionsExt;

    // Arrange
    let dir = TempDir::new().unwrap();
    let lock_path = dir.path().join(LOCKFILE_NAME);
    let probe_path = dir.path().join("umask_probe.txt");
    let _ = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe_path)
        .unwrap();
    let probe_mode = fs::metadata(&probe_path).unwrap().permissions().mode() & 0o777;

    // Act: create brand-new lockfile
    save_lockfile(dir.path(), &Lockfile::default()).unwrap();
    let created_mode = fs::metadata(&lock_path).unwrap().permissions().mode() & 0o777;

    // Assert: brand-new lockfile matches sibling file's umask-derived mode (0o666 & !umask)
    assert_eq!(created_mode, probe_mode);

    // Act: restrict lockfile to 0o600 and overwrite atomically
    fs::set_permissions(&lock_path, fs::Permissions::from_mode(0o600)).unwrap();
    let mut updated = Lockfile::default();
    let binding = Binding {
        source: "README.md".to_owned(),
        target: "src/lib.rs#version".to_owned(),
        slice: SliceKind::Value,
        sig: "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_owned(),
        snapshot: Some("1".to_owned()),
        snapshot_truncated: false,
        id: String::new(),
    };
    updated.insert_binding(binding.key(), binding);
    save_lockfile(dir.path(), &updated).unwrap();
    let preserved_mode = fs::metadata(&lock_path).unwrap().permissions().mode() & 0o777;

    // Assert: existing 0o600 mode is preserved across atomic rewrite
    assert_eq!(preserved_mode, 0o600);
    assert_eq!(load_lockfile(dir.path()).unwrap(), updated);
}

#[test]
fn test_load_lockfile_rejects_dotted_key_bomb_fast_and_bounds_toml_errors() {
    use std::fmt::Write as _;
    use std::time::{Duration, Instant};

    // Arrange: shallow wide dotted-key bomb (>1000 dots, depth <= 16) + 256 KiB invalid TOML
    let dir = TempDir::new().unwrap();
    let lock_path = dir.path().join(LOCKFILE_NAME);
    let mut dotted_bomb = String::with_capacity(120 * 32);
    let suffix = ".a".repeat(10);
    for idx in 0..120 {
        writeln!(dotted_bomb, "k{idx}{suffix}=1").unwrap();
    }
    let huge_invalid = format!("version = \"{}", "x".repeat(256 * 1024));

    // Act
    fs::write(&lock_path, &dotted_bomb).unwrap();
    let start = Instant::now();
    let bomb_err = load_lockfile(dir.path()).unwrap_err();
    let elapsed = start.elapsed();

    fs::write(&lock_path, &huge_invalid).unwrap();
    let invalid_err = load_lockfile(dir.path()).unwrap_err();

    // Assert
    let bomb_msg = bomb_err.to_string();
    assert!(matches!(bomb_err, ClaimLockError::Lockfile(_)));
    assert!(
        bomb_msg.contains("maximum complexity limit"),
        "unexpected lockfile bomb error: {bomb_msg}"
    );
    assert!(
        elapsed < Duration::from_millis(100),
        "lockfile dotted-key bomb took too long: {elapsed:?}"
    );

    let invalid_msg = invalid_err.to_string();
    assert!(matches!(invalid_err, ClaimLockError::Lockfile(_)));
    assert!(
        invalid_msg.len() < 512,
        "lockfile TOML error exceeded 512 bytes ({} bytes): {invalid_msg}",
        invalid_msg.len()
    );
    assert!(!invalid_msg.contains("^^^"));
    assert!(!invalid_msg.contains("xxxxxxxxxxxxxxxx"));
}

#[test]
fn test_load_lockfile_rejects_oversized_snapshot_bytes_and_lines() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let lock_path = dir.path().join(LOCKFILE_NAME);
    let make_toml = |snap: &str| {
        format!(
            "version = 1\n[[bindings]]\nsource = \"a.md\"\ntarget = \"a.py#f\"\nslice = \"body\"\nsig = \"sha256:1\"\nsnapshot = '''\n{snap}'''\n"
        )
    };
    let ok_40_lines = "x\n".repeat(MAX_SNAPSHOT_LINES);
    let ok_max_bytes = "a".repeat(MAX_SNAPSHOT_BYTES);
    let too_many_lines = "\n".repeat(MAX_SNAPSHOT_LINES + 1);
    let too_many_bytes = "a".repeat(MAX_SNAPSHOT_BYTES + 1);

    // Act & Assert: exact boundaries succeed
    fs::write(&lock_path, make_toml(&ok_40_lines)).unwrap();
    assert_eq!(load_lockfile(dir.path()).unwrap().bindings().len(), 1);
    fs::write(&lock_path, make_toml(&ok_max_bytes)).unwrap();
    assert_eq!(load_lockfile(dir.path()).unwrap().bindings().len(), 1);

    // Act & Assert: oversized lines and bytes are rejected cleanly
    for payload in [too_many_lines, too_many_bytes] {
        fs::write(&lock_path, make_toml(&payload)).unwrap();
        let err = load_lockfile(dir.path()).unwrap_err();
        assert!(matches!(err, ClaimLockError::Lockfile(_)));
        assert!(
            err.to_string().contains("snapshot exceeds limit"),
            "unexpected error: {err}"
        );
    }
}
