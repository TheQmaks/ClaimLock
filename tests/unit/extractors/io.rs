use std::fs;

use tempfile::TempDir;

use super::*;
use crate::models::{DEFAULT_MAX_FILE_BYTES, IssueKind};

#[test]
fn test_read_utf8_normalized_normalizes_crlf_and_rejects_binary() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let crlf_file = dir.path().join("crlf.txt");
    let lf_file = dir.path().join("lf.txt");
    let bin_file = dir.path().join("img.png");
    fs::write(&crlf_file, b"a\r\nb\r\n").unwrap();
    fs::write(&lf_file, b"a\nb\n").unwrap();
    fs::write(&bin_file, [0x89, b'P', b'N', b'G', 0xFF, 0x00]).unwrap();

    // Act
    let a =
        read_utf8_normalized_with_limit(&crlf_file, "crlf.txt", DEFAULT_MAX_FILE_BYTES).unwrap();
    let b = read_utf8_normalized_with_limit(&lf_file, "lf.txt", DEFAULT_MAX_FILE_BYTES).unwrap();
    let bin_err =
        read_utf8_normalized_with_limit(&bin_file, "img.png", DEFAULT_MAX_FILE_BYTES).unwrap_err();

    // Assert
    assert_eq!(a, b);
    assert_eq!(a, "a\nb\n");
    assert!(matches!(
        bin_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ..
        }
    ));
}

#[test]
fn test_read_utf8_normalized_rejects_directory_invalid_utf8_and_oversized() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let sub = dir.path().join("subdir");
    fs::create_dir_all(&sub).unwrap();
    let bad_utf8 = dir.path().join("bad_utf8.txt");
    fs::write(&bad_utf8, b"hello \xff\xfe world\n").unwrap();
    let big = dir.path().join("big.txt");
    fs::write(&big, "a".repeat(64)).unwrap();

    // Act
    let dir_err = check_regular_file_exists(&sub, "subdir").unwrap_err();
    let utf8_err =
        read_utf8_normalized_with_limit(&bad_utf8, "bad_utf8.txt", DEFAULT_MAX_FILE_BYTES)
            .unwrap_err();
    let big_err = read_utf8_normalized_with_limit(&big, "big.txt", 32).unwrap_err();

    // Assert
    assert!(matches!(
        dir_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            detail,
            ..
        } if detail.contains("not a regular file")
    ));
    assert!(matches!(
        utf8_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            detail,
            ..
        } if detail.contains("valid UTF-8")
    ));
    assert!(matches!(
        big_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            detail,
            ..
        } if detail.contains("exceeds maximum size")
    ));
}

#[cfg(unix)]
#[test]
fn test_open_target_file_rejects_fifo_without_blocking() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let fifo = dir.path().join("pipe.txt");
    crate::config::tests::create_fifo(&fifo);

    // Act
    let opened = open_target_file(&fifo).unwrap();
    let opened_meta = opened.metadata().unwrap();
    let err =
        read_utf8_normalized_with_limit(&fifo, "pipe.txt", DEFAULT_MAX_FILE_BYTES).unwrap_err();

    // Assert
    assert!(!opened_meta.file_type().is_file());
    assert!(matches!(
        err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            detail,
            ..
        } if detail.contains("not a regular file")
    ));
}

#[cfg(unix)]
#[test]
fn test_open_target_file_and_inspect_reject_leaf_symlinks_nofollow() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let real = dir.path().join("real.txt");
    let link = dir.path().join("link.txt");
    fs::write(&real, "secret\n").unwrap();
    std::os::unix::fs::symlink(&real, &link).unwrap();

    // Act
    let open_err = open_target_file(&link).unwrap_err();
    let read_err =
        read_utf8_normalized_with_limit(&link, "link.txt", DEFAULT_MAX_FILE_BYTES).unwrap_err();
    let exists_err = check_regular_file_exists(&link, "link.txt").unwrap_err();

    // Assert
    assert!(is_symlink_open_error(&open_err));
    assert!(matches!(
        read_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            detail,
            ..
        } if detail.contains("not a regular file")
    ));
    assert!(matches!(
        exists_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            detail,
            ..
        } if detail.contains("not a regular file")
    ));
}
