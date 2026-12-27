use std::fs;

use tempfile::TempDir;

use super::*;

#[test]
fn modifier_and_empty_selector_errors_attach_resolved_target_and_hops() {
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("app.rs"), "pub fn f() {}\n").unwrap();
    let canon = fs::canonicalize(dir.path()).unwrap();

    let err_mod = parse_directive_body_with_root(
        "app.rs#f (bogus)",
        &canon,
        "doc.md",
        1,
        String::new(),
        None,
    )
    .unwrap_err();
    assert_eq!(err_mod.kind, IssueKind::UnsupportedSlice);
    assert_eq!(err_mod.target_path.as_deref(), Some("app.rs"));

    let err_sel =
        parse_directive_body_with_root("app.rs# (body)", &canon, "doc.md", 2, String::new(), None)
            .unwrap_err();
    assert_eq!(err_sel.kind, IssueKind::InvalidTarget);
    assert_eq!(err_sel.target_path.as_deref(), Some("app.rs"));
}

#[cfg(unix)]
#[test]
fn malformed_selector_error_attaches_resolved_target_and_symlink_hops() {
    // Arrange (Pass 37 #31): malformed selector on symlinked target must attach resolution metadata
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("real.rs"), "pub fn f() {}\n").unwrap();
    std::os::unix::fs::symlink("real.rs", dir.path().join("link.rs")).unwrap();
    let canon = fs::canonicalize(dir.path()).unwrap();

    // Act
    let err = parse_directive_body_with_root(
        "link.rs#f(int (signature)",
        &canon,
        "doc.md",
        1,
        String::new(),
        None,
    )
    .unwrap_err();

    // Assert
    assert_eq!(err.kind, IssueKind::InvalidTarget);
    assert_eq!(err.target_path.as_deref(), Some("link.rs"));
    assert_eq!(err.resolved_target_path.as_deref(), Some("real.rs"));
    assert_eq!(err.symlink_hops, vec!["link.rs".to_owned()]);
}
