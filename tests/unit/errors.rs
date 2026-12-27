use std::io::{Error as IoError, ErrorKind};

use super::*;

#[test]
fn test_code_returns_stable_machine_codes_for_all_variants() {
    // Arrange
    let expected = [
        "CONFIG_ERROR",
        "LOCKFILE_ERROR",
        "TARGET_ERROR",
        "GIT_ERROR",
        "USAGE_ERROR",
        "SERIALIZATION_ERROR",
        "IO_ERROR",
    ];
    let errors = [
        ClaimLockError::Config("bad toml".to_owned()),
        ClaimLockError::Lockfile("corrupt".to_owned()),
        ClaimLockError::target_resolution(IssueKind::Broken, "src/app.rs", "missing"),
        ClaimLockError::Git("status failed".to_owned()),
        ClaimLockError::Usage("missing arg".to_owned()),
        ClaimLockError::Serialization("json failed".to_owned()),
        ClaimLockError::from(IoError::new(ErrorKind::NotFound, "missing file")),
    ];

    // Act
    let actual = errors.map(|err| err.code());

    // Assert
    assert_eq!(actual, expected);
}

#[test]
fn test_display_formats_all_variants_and_io_from_conversion() {
    // Arrange
    let expected = [
        "configuration error: bad toml",
        "lockfile error: unsupported version 2",
        "AMBIGUOUS_TARGET for target 'src/a.rs#dup': matched 2 symbols",
        "git error: rev-parse failed",
        "invalid usage: missing <source>",
        "serialization error: invalid utf8",
        "I/O error: missing file",
    ];
    let errors = [
        ClaimLockError::Config("bad toml".to_owned()),
        ClaimLockError::Lockfile("unsupported version 2".to_owned()),
        ClaimLockError::target_resolution(
            IssueKind::AmbiguousTarget,
            "src/a.rs#dup",
            "matched 2 symbols",
        ),
        ClaimLockError::Git("rev-parse failed".to_owned()),
        ClaimLockError::Usage("missing <source>".to_owned()),
        ClaimLockError::Serialization("invalid utf8".to_owned()),
        ClaimLockError::from(IoError::new(ErrorKind::NotFound, "missing file")),
    ];

    // Act
    let actual = errors.map(|err| err.to_string());

    // Assert
    assert_eq!(actual, expected);
}

#[test]
fn test_target_resolution_constructors_set_expected_kind_target_and_detail() {
    // Arrange
    let expected = [
        (
            IssueKind::AmbiguousTarget,
            "src/lib.rs#dup",
            "matched 2 symbols",
        ),
        (IssueKind::Broken, "src/missing.rs", "file not found"),
        (IssueKind::InvalidTarget, "../escape.rs", "escapes repo"),
        (
            IssueKind::UnsupportedSlice,
            "config.json#key",
            "deps not supported",
        ),
    ];

    // Act
    let constructed = [
        ClaimLockError::target_resolution(
            IssueKind::AmbiguousTarget,
            "src/lib.rs#dup",
            "matched 2 symbols",
        ),
        ClaimLockError::broken_target("src/missing.rs", "file not found"),
        ClaimLockError::invalid_target("../escape.rs", "escapes repo"),
        ClaimLockError::unsupported_slice("config.json#key", "deps not supported"),
    ];
    let actual = constructed.map(|err| match err {
        ClaimLockError::TargetResolution {
            kind,
            target,
            detail,
        } => (kind, target, detail),
        other => panic!("expected TargetResolution variant, got {other:?}"),
    });

    // Assert
    assert_eq!(
        actual,
        expected.map(|(kind, target, detail)| (kind, target.to_owned(), detail.to_owned()))
    );
}

#[test]
fn test_into_target_issue_preserves_target_resolution_and_maps_other_variants_to_broken() {
    // Arrange
    let expected = [
        (IssueKind::AmbiguousTarget, "matched 2 symbols"),
        (IssueKind::Broken, "file not found"),
        (IssueKind::InvalidTarget, "escapes repo"),
        (IssueKind::UnsupportedSlice, "deps not supported"),
        (IssueKind::Broken, "configuration error: bad toml"),
        (IssueKind::Broken, "lockfile error: corrupt"),
        (IssueKind::Broken, "git error: diff failed"),
        (IssueKind::Broken, "invalid usage: bad flag"),
        (IssueKind::Broken, "serialization error: json failed"),
        (IssueKind::Broken, "I/O error: permission denied"),
    ];
    let errors = [
        ClaimLockError::target_resolution(
            IssueKind::AmbiguousTarget,
            "src/lib.rs#dup",
            "matched 2 symbols",
        ),
        ClaimLockError::broken_target("src/missing.rs", "file not found"),
        ClaimLockError::invalid_target("../escape.rs", "escapes repo"),
        ClaimLockError::unsupported_slice("config.json#key", "deps not supported"),
        ClaimLockError::Config("bad toml".to_owned()),
        ClaimLockError::Lockfile("corrupt".to_owned()),
        ClaimLockError::Git("diff failed".to_owned()),
        ClaimLockError::Usage("bad flag".to_owned()),
        ClaimLockError::Serialization("json failed".to_owned()),
        ClaimLockError::from(IoError::new(
            ErrorKind::PermissionDenied,
            "permission denied",
        )),
    ];

    // Act
    let actual = errors.map(ClaimLockError::into_target_issue);

    // Assert
    assert_eq!(
        actual,
        expected.map(|(kind, detail)| (kind, detail.to_owned()))
    );
}
