use std::fs;
use std::path::Path;

use memchr::memmem;
use tempfile::TempDir;

use super::*;
use crate::models::{DEFAULT_MAX_FILE_BYTES, IssueKind, SliceKind};

pub(super) fn scan_file(repo_root: &Path, rel_path: &str) -> Result<ScanResult, ClaimLockError> {
    let canonical_root = fs::canonicalize(repo_root).map_err(|err| {
        ClaimLockError::Config(format!(
            "failed to resolve repository root {}: {err}",
            repo_root.display()
        ))
    })?;
    let finder = memmem::Finder::new(CLAIMLOCK_NEEDLE);
    scan_file_with_root(
        &canonical_root,
        &RepoMounts::default(),
        rel_path,
        DEFAULT_MAX_FILE_BYTES,
        &finder,
        None,
    )
}

fn scan_repo(repo_root: &Path, rel_paths: &[String]) -> Result<ScanResult, ClaimLockError> {
    scan_repo_with_limit(repo_root, rel_paths, DEFAULT_MAX_FILE_BYTES)
}

#[test]
fn test_treesitter_languages_scan_only_real_comments_not_strings() {
    // Arrange
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("worker.py"),
        concat!(
            "DOC = \"\"\"\n",
            "# claimlock: fake/docstring.py (exists)\n",
            "\"\"\"\n",
            "# Must match backend topic name.\n",
            "# claimlock: backend/events.py#ORDERS_TOPIC (value)\n",
            "TOPIC = 'orders.v1'\n",
        ),
    )
    .unwrap();
    fs::write(
        dir.path().join("client.ts"),
        concat!(
            "const example = `\n// claimlock: fake/template.ts (exists)\n`;\n",
            "const v = 'v1'; // claimlock: api/spec.yaml#version\n",
        ),
    )
    .unwrap();
    fs::write(
        dir.path().join("consumer.go"),
        concat!(
            "package main\n",
            "const raw = `\n// claimlock: fake/goraw.go (exists)\n`\n",
            "// claimlock: backend/events.py#ORDERS_TOPIC (value)\n",
            "const Topic = \"orders.v1\"\n",
        ),
    )
    .unwrap();

    // Act
    let py = scan_file(dir.path(), "worker.py").unwrap();
    let ts = scan_file(dir.path(), "client.ts").unwrap();
    let go = scan_file(dir.path(), "consumer.go").unwrap();

    // Assert
    assert_eq!(py.errors, Vec::new());
    assert_eq!(py.directives.len(), 1);
    assert_eq!(py.directives[0].target(), "backend/events.py#ORDERS_TOPIC");
    assert_eq!(
        py.directives[0].claim_text,
        "Must match backend topic name."
    );

    assert_eq!(ts.errors, Vec::new());
    assert_eq!(ts.directives.len(), 1);
    assert_eq!(ts.directives[0].target(), "api/spec.yaml#version");
    assert_eq!(ts.directives[0].slice, SliceKind::Value);
    assert_eq!(ts.directives[0].claim_text, "const v = 'v1';");

    assert_eq!(go.errors, Vec::new());
    assert_eq!(go.directives.len(), 1);
    assert_eq!(go.directives[0].claim_text, "const Topic = \"orders.v1\"");
}

#[test]
fn test_directive_parsing_quoted_paths_errors_and_duplicate_binding_disambiguation() {
    // Arrange
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("doc.md"),
        concat!(
            "Quoted path claim. <!-- claimlock: \"./dir with space/a.py\"#fn (signature) id=v1 -->\n",
            "Duplicate 1. <!-- claimlock: src/a.py#fn (deps) -->\n",
            "Duplicate 2. <!-- claimlock: src/a.py#fn (deps) -->\n",
            "Disambiguated. <!-- claimlock: src/a.py#fn (deps) id=second -->\n",
            "Bad slice. <!-- claimlock: src/a.py#fn (bogus) -->\n",
            "Escape. <!-- claimlock: ../secret.py (exists) -->\n",
            "Bad id. <!-- claimlock: src/a.py#fn (exists) id=a/b -->\n",
        ),
    )
    .unwrap();

    // Act
    let res = scan_file(dir.path(), "doc.md").unwrap();

    // Assert
    assert_eq!(res.directives.len(), 3);
    assert_eq!(res.directives[0].target_path, "dir with space/a.py");
    assert_eq!(res.directives[0].selector.as_deref(), Some("fn"));
    assert_eq!(res.directives[0].slice, SliceKind::Signature);
    assert_eq!(res.directives[0].id, "v1");
    assert_eq!(res.directives[1].id, "");
    assert_eq!(res.directives[2].id, "second");

    assert_eq!(res.errors.len(), 4);
    assert_eq!(res.errors[0].kind, IssueKind::DuplicateBinding);
    assert_eq!(res.errors[1].kind, IssueKind::UnsupportedSlice);
    assert_eq!(res.errors[2].kind, IssueKind::InvalidTarget);
    assert_eq!(res.errors[3].kind, IssueKind::InvalidTarget);
}

#[test]
fn test_binary_and_non_utf8_files_are_skipped_silently() {
    // Arrange
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("image.bin"),
        b"\x89PNG\x00# claimlock: a.py (exists)\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("latin1.txt"),
        b"\xff\xfe# claimlock: a.py (exists)\n",
    )
    .unwrap();

    // Act
    let res = scan_repo(
        dir.path(),
        &["image.bin".to_owned(), "latin1.txt".to_owned()],
    )
    .unwrap();

    // Assert
    assert_eq!(res.directives, Vec::new());
    assert_eq!(res.errors, Vec::new());
}

#[test]
fn test_scanner_claim_truncation_and_oversized_skip() {
    // Arrange
    let dir = TempDir::new().unwrap();
    // Huge paragraph truncated to MAX_CLAIM_TEXT_BYTES on char boundary
    let huge = format!(
        "{}\n<!-- claimlock: src/a.rs (exists) -->\n",
        "Я".repeat(2000)
    );
    fs::write(dir.path().join("huge.md"), huge).unwrap();
    // Oversized consumer file tracked in skipped_oversized
    fs::write(dir.path().join("big.md"), "a".repeat(200)).unwrap();

    // Act
    let huge_res = scan_file(dir.path(), "huge.md").unwrap();
    let oversized = scan_repo_with_limit(dir.path(), &["big.md".to_owned()], 64).unwrap();

    // Assert
    assert_eq!(huge_res.directives.len(), 1);
    assert!(huge_res.directives[0].claim_text.len() <= MAX_CLAIM_TEXT_BYTES);
    assert_ne!(huge_res.directives[0].claim_text, "");

    assert!(oversized.skipped_oversized.contains("big.md"));
}

#[test]
fn test_large_file_stream_prefilter_boundary_and_selector_parentheses_brackets() {
    // Arrange: build a >64KiB Markdown file where `claimlock:` straddles the 8192-byte sniff boundary
    let dir = TempDir::new().unwrap();
    let mut boundary_md = "x".repeat(BINARY_SNIFF_BYTES - 5);
    boundary_md
        .push_str("\n<!-- claimlock: src/Gson.java#Gson.fromJson(Reader, Type) (signature) -->\n");
    boundary_md.push_str(&"y".repeat(70_000));
    fs::write(dir.path().join("boundary.md"), boundary_md).unwrap();

    // >64KiB file with no directive must skip via streaming prefilter cleanly
    fs::write(dir.path().join("bundle.min.js"), "var a=1;".repeat(12_000)).unwrap();

    // >64KiB file containing `claimlock:` AND a late NUL byte must still be treated as binary
    let mut late_nul = "// claimlock: src/a.py (exists)\n".to_owned();
    late_nul.push_str(&"z".repeat(70_000));
    let mut late_nul_bytes = late_nul.into_bytes();
    late_nul_bytes.push(0);
    fs::write(dir.path().join("late_nul.js"), late_nul_bytes).unwrap();

    // Directive parser preserves spaces in Java parens and bracket predicates
    fs::write(
        dir.path().join("selectors.md"),
        concat!(
            "Java overload. <!-- claimlock: src/Gson.java#Gson.fromJson(Reader, Type) (signature) -->\n",
            "Java zero-arg. <!-- claimlock: src/Gson.java#Gson.excluder() (signature) -->\n",
            "YAML keyed. <!-- claimlock: .github/ci.yml#jobs.build.steps[name=\"Set up Bun\"].run (value) -->\n",
            "TOML regex. <!-- claimlock: pyproject.toml#dependency-groups.dev[~=\"^prek\\\\b\"] (value) -->\n",
        ),
    )
    .unwrap();

    // Act
    let b_res = scan_file(dir.path(), "boundary.md").unwrap();
    let js_res = scan_file(dir.path(), "bundle.min.js").unwrap();
    let nul_res = scan_file(dir.path(), "late_nul.js").unwrap();
    let sel_res = scan_file(dir.path(), "selectors.md").unwrap();

    // Assert
    assert_eq!(b_res.errors, Vec::new());
    assert_eq!(b_res.directives.len(), 1);
    assert_eq!(
        b_res.directives[0].selector.as_deref(),
        Some("Gson.fromJson(Reader, Type)")
    );
    assert_eq!(b_res.directives[0].slice, SliceKind::Signature);

    assert_eq!(js_res.directives, Vec::new());
    assert_eq!(js_res.errors, Vec::new());
    assert_eq!(nul_res.directives, Vec::new());
    assert_eq!(nul_res.errors, Vec::new());

    assert_eq!(sel_res.errors, Vec::new());
    assert_eq!(sel_res.directives.len(), 4);
    assert_eq!(
        sel_res.directives[0].selector.as_deref(),
        Some("Gson.fromJson(Reader, Type)")
    );
    assert_eq!(sel_res.directives[0].slice, SliceKind::Signature);
    assert_eq!(
        sel_res.directives[1].selector.as_deref(),
        Some("Gson.excluder()")
    );
    assert_eq!(
        sel_res.directives[2].selector.as_deref(),
        Some("jobs.build.steps[name=\"Set up Bun\"].run")
    );
    assert_eq!(
        sel_res.directives[3].selector.as_deref(),
        Some("dependency-groups.dev[~=\"^prek\\\\b\"]")
    );
}

#[test]
fn test_scan_xml_file_extracts_html_style_claimlock_directives() {
    // Arrange
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("pom.xml"),
        "<project>\n  <!-- claimlock: README.md#build (exists) -->\n  <version>1.0</version>\n</project>\n",
    )
    .unwrap();

    // Act
    let res = scan_file(dir.path(), "pom.xml").unwrap();

    // Assert
    assert_eq!(res.errors, Vec::new());
    assert_eq!(res.directives.len(), 1);
    assert_eq!(res.directives[0].target_path, "README.md");
    assert_eq!(res.directives[0].selector.as_deref(), Some("build"));
    assert_eq!(res.directives[0].slice, SliceKind::Exists);
}

#[test]
fn test_scan_file_treats_vanished_not_found_file_as_empty_result() {
    // Arrange
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("kept.md"),
        "Claim. <!-- claimlock: README.md (exists) -->\n",
    )
    .unwrap();

    // Act
    let single = scan_file(dir.path(), "vanished.tmp").unwrap();
    let repo = scan_repo(
        dir.path(),
        &["kept.md".to_owned(), "vanished.tmp".to_owned()],
    )
    .unwrap();

    // Assert
    assert_eq!(single, ScanResult::default());
    assert_eq!(repo.errors, Vec::new());
    assert_eq!(repo.directives.len(), 1);
    assert_eq!(repo.directives[0].source, "kept.md");
}

#[test]
fn test_scan_repo_parallel_returns_first_error_deterministically() {
    // Arrange: >= PARALLEL_SCAN_THRESHOLD paths with two failing entries at different indices
    let dir = TempDir::new().unwrap();
    let mut paths = Vec::new();
    for i in 0..20 {
        let name = format!("file_{i:02}.md");
        fs::write(dir.path().join(&name), "No directives here.\n").unwrap();
        paths.push(name);
    }
    paths[3] = "../first_escape.md".to_owned();
    paths[17] = "../second_escape.md".to_owned();

    // Act & Assert: repeated parallel scans must always surface the lowest-index error
    for _ in 0..10 {
        let err = scan_repo(dir.path(), &paths).unwrap_err();
        match err {
            ClaimLockError::TargetResolution { target, .. } => {
                assert_eq!(target, "../first_escape.md");
            }
            other => panic!("expected TargetResolution, got {other:?}"),
        }
    }
}

#[test]
fn test_large_file_stream_prefilter_oversized_respects_limit() {
    // Arrange: >64KiB file exceeding a 70KiB max_file_bytes limit
    let dir = TempDir::new().unwrap();
    let mut huge = "// claimlock: src/a.rs (exists)\n".to_owned();
    huge.push_str(&"x".repeat(80 * 1024));
    fs::write(dir.path().join("huge.rs"), huge).unwrap();

    // Act
    let res = scan_repo_with_limit(dir.path(), &["huge.rs".to_owned()], 70 * 1024).unwrap();

    // Assert
    assert_eq!(res.directives, Vec::new());
    assert!(res.skipped_oversized.contains("huge.rs"));
}

#[test]
fn test_scanner_roundtrip_parses_predicate_and_java_overload_directives() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let md = dir.path().join("GUIDE.md");
    fs::write(
        &md,
        concat!(
            "<!-- claimlock: .github/workflows/test.yml#jobs.test.steps[name=\"Set up Bun\"].uses (value) -->\n",
            "Bun CI step.\n",
            "<!-- claimlock: pyproject.toml#dependency-groups.dev[~=\"^prek[>=<]\"] (value) -->\n",
            "Prek dev tool.\n",
            "<!-- claimlock: src/Gson.java#Gson.fromJson(Reader, Type) (signature) -->\n",
            "Gson reader overload.\n",
        ),
    )
    .unwrap();

    // Act
    let scan =
        scan_repo_with_limit(dir.path(), &["GUIDE.md".to_owned()], DEFAULT_MAX_FILE_BYTES).unwrap();

    // Assert
    assert_eq!(scan.errors, Vec::new());
    assert_eq!(scan.directives.len(), 3);
    assert_eq!(
        scan.directives[0].selector.as_deref(),
        Some(r#"jobs.test.steps[name="Set up Bun"].uses"#)
    );
    assert_eq!(scan.directives[0].slice, SliceKind::Value);
    assert_eq!(
        scan.directives[1].selector.as_deref(),
        Some(r#"dependency-groups.dev[~="^prek[>=<]"]"#)
    );
    assert_eq!(scan.directives[1].slice, SliceKind::Value);
    assert_eq!(
        scan.directives[2].selector.as_deref(),
        Some("Gson.fromJson(Reader, Type)")
    );
    assert_eq!(scan.directives[2].slice, SliceKind::Signature);

    // Unclosed `[` in selector must fail at scan time as InvalidTarget instead of swallowing modifiers.
    let bad_md = dir.path().join("BAD.md");
    fs::write(
        &bad_md,
        "<!-- claimlock: workflow.yml#jobs.test.steps[id=foo (value) id=ci -->\n",
    )
    .unwrap();
    let bad_scan =
        scan_repo_with_limit(dir.path(), &["BAD.md".to_owned()], DEFAULT_MAX_FILE_BYTES).unwrap();
    assert_eq!(bad_scan.directives, Vec::new());
    assert_eq!(bad_scan.errors.len(), 1);
    assert_eq!(bad_scan.errors[0].kind, IssueKind::InvalidTarget);
}

#[cfg(unix)]
#[test]
fn test_open_regular_scan_file_rejects_toctou_symlink_swap() {
    // Arrange: obtain regular-file metadata, then swap path for a symlink to an external file
    let outer = TempDir::new().unwrap();
    let repo = outer.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    let secret = outer.path().join("secret.md");
    fs::write(&secret, "<!-- claimlock: README.md (exists) -->\n").unwrap();
    let target = repo.join("doc.md");
    fs::write(&target, "placeholder\n").unwrap();
    let stale_regular_meta = fs::symlink_metadata(&target).unwrap();

    fs::remove_file(&target).unwrap();
    std::os::unix::fs::symlink(&secret, &target).unwrap();

    // Act
    let opened = open_regular_scan_file(&target, Some(stale_regular_meta)).unwrap();

    // Assert: O_NOFOLLOW catches the race even with stale cached regular-file metadata
    assert!(opened.is_none());
}

#[cfg(unix)]
#[test]
fn test_open_regular_scan_file_rejects_fifo_without_blocking() {
    // Arrange: simulate a TOCTOU swap from regular file to FIFO with stale cached regular metadata
    let dir = TempDir::new().unwrap();
    let target = dir.path().join("doc.md");
    fs::write(&target, "placeholder\n").unwrap();
    let stale_regular_meta = fs::symlink_metadata(&target).unwrap();
    fs::remove_file(&target).unwrap();
    crate::config::tests::create_fifo(&target);

    // Act: O_NONBLOCK avoids blocking on open, then opened fstat rejects the FIFO cleanly
    let opened = open_regular_scan_file(&target, Some(stale_regular_meta)).unwrap();

    // Assert
    assert!(opened.is_none());
}

#[test]
fn test_duplicate_binding_preserves_normalized_target_slice_id_and_tailored_detail() {
    // Arrange
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("doc.md"),
        concat!(
            "First no-id. <!-- claimlock: src/a.py#fn (deps) -->\n",
            "Dup no-id. <!-- claimlock: \"./src/a.py\"#fn (deps) -->\n",
            "First with-id. <!-- claimlock: src/a.py#fn (signature) id=foo -->\n",
            "Dup with-id. <!-- claimlock: ./src/a.py#fn (signature) id=foo -->\n",
        ),
    )
    .unwrap();

    // Act
    let res = scan_file(dir.path(), "doc.md").unwrap();

    // Assert
    assert_eq!(res.directives.len(), 2);
    assert_eq!(
        res.errors,
        vec![
            DirectiveErrorItem {
                source: "doc.md".to_owned(),
                line: 2,
                kind: IssueKind::DuplicateBinding,
                raw_target: "src/a.py#fn".to_owned(),
                target_path: Some("src/a.py".to_owned()),
                resolved_target_path: None,
                symlink_hops: Vec::new(),
                slice: Some(SliceKind::Deps),
                id: String::new(),
                detail: "duplicate binding in same file (first seen at line 1); add id=<slug> to disambiguate".to_owned(),
                claim_text: "Dup no-id.".to_owned(),
            },
            DirectiveErrorItem {
                source: "doc.md".to_owned(),
                line: 4,
                kind: IssueKind::DuplicateBinding,
                raw_target: "src/a.py#fn".to_owned(),
                target_path: Some("src/a.py".to_owned()),
                resolved_target_path: None,
                symlink_hops: Vec::new(),
                slice: Some(SliceKind::Signature),
                id: "foo".to_owned(),
                detail: "duplicate binding in same file with id=foo (first seen at line 3); use a distinct id=<slug>".to_owned(),
                claim_text: "Dup with-id.".to_owned(),
            },
        ]
    );
}

#[test]
fn test_scanner_allows_unquoted_predicate_quotes_while_rejecting_unclosed_quoted_predicates() {
    // Arrange
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("doc.md"),
        concat!(
            "<!-- claimlock: c.yaml#items[name=O'Reilly].id (value) -->\n",
            "Unquoted apostrophe.\n\n",
            "<!-- claimlock: c.yaml#items[expr=a='b].id (value) -->\n",
            "Second equals with quote.\n\n",
            "<!-- claimlock: c.yaml#items[name=\"Set up Bun\"].id (value) -->\n",
            "Quoted value.\n\n",
            "<!-- claimlock: c.yaml#items[\"a'b\"].id (value) -->\n",
            "Quoted key containing apostrophe.\n\n",
            "<!-- claimlock: c.json#items[name=a[b].v (value) -->\n",
            "Unquoted bracket inside predicate value.\n\n",
            "<!-- claimlock: Foo.java#Foo.bar(String[][]) (signature) -->\n",
            "Java multi-dimensional array parameter.\n\n",
            "<!-- claimlock: c.yaml#items[name=\"unclosed].id (value) -->\n",
            "Unclosed quoted value.\n",
        ),
    )
    .unwrap();

    // Act
    let res = scan_file(dir.path(), "doc.md").unwrap();

    // Assert
    let selectors: Vec<&str> = res
        .directives
        .iter()
        .filter_map(|d| d.selector.as_deref())
        .collect();
    assert_eq!(
        selectors,
        vec![
            "items[name=O'Reilly].id",
            "items[expr=a='b].id",
            "items[name=\"Set up Bun\"].id",
            "items[\"a'b\"].id",
            "items[name=a[b].v",
            "Foo.bar(String[][])",
        ]
    );
    assert_eq!(res.errors.len(), 1);
    assert_eq!(res.errors[0].kind, IssueKind::InvalidTarget);
    assert!(res.errors[0].detail.contains("unclosed quote"));
}

#[test]
fn test_scanner_enforces_max_selector_bytes_boundary() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let exact = "a".repeat(MAX_SELECTOR_BYTES);
    let over = "a".repeat(MAX_SELECTOR_BYTES + 1);
    let over_quoted = format!("items[name=\"{}\"]", "a".repeat(MAX_SELECTOR_BYTES));
    fs::write(
        dir.path().join("doc.md"),
        format!(
            "<!-- claimlock: cfg.json#{exact} (value) -->\n\
             <!-- claimlock: cfg.json#{over} (value) -->\n\
             <!-- claimlock: cfg.json#{over_quoted} (value) -->\n"
        ),
    )
    .unwrap();

    // Act
    let res = scan_file(dir.path(), "doc.md").unwrap();

    // Assert
    assert_eq!(res.directives.len(), 1);
    assert_eq!(res.directives[0].selector.as_deref(), Some(exact.as_str()));
    assert_eq!(res.errors.len(), 2);
    for err in &res.errors {
        assert_eq!(err.kind, IssueKind::InvalidTarget);
        assert!(
            err.detail.contains("exceeds maximum"),
            "got: {}",
            err.detail
        );
    }
}

#[cfg(unix)]
#[test]
fn test_scanner_handles_unix_colon_backslash_and_deep_source_paths_without_aliasing() {
    // Arrange: real Unix filenames with `:`, literal `\`, and a nested subdir `a/b.md`
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("target.txt"), "ok\n").unwrap();
    fs::write(
        dir.path().join("a:b.md"),
        "Colon doc. <!-- claimlock: target.txt (exists) -->\n",
    )
    .unwrap();
    fs::write(
        dir.path().join(r"a\b.md"),
        "Backslash doc. <!-- claimlock: target.txt (exists) -->\n",
    )
    .unwrap();
    fs::create_dir_all(dir.path().join("a")).unwrap();
    fs::write(
        dir.path().join("a/b.md"),
        "Subdir doc. <!-- claimlock: target.txt (exists) -->\n",
    )
    .unwrap();

    // Act
    let colon_res = scan_file(dir.path(), "a:b.md").unwrap();
    let backslash_res = scan_file(dir.path(), r"a\b.md").unwrap();
    let subdir_res = scan_file(dir.path(), "a/b.md").unwrap();

    // Assert: each file resolves independently with zero errors and distinct claim text
    assert_eq!(colon_res.errors, Vec::new());
    assert_eq!(colon_res.directives.len(), 1);
    assert_eq!(colon_res.directives[0].claim_text, "Colon doc.");
    assert_eq!(backslash_res.errors, Vec::new());
    assert_eq!(backslash_res.directives.len(), 1);
    assert_eq!(backslash_res.directives[0].claim_text, "Backslash doc.");
    assert_eq!(subdir_res.errors, Vec::new());
    assert_eq!(subdir_res.directives.len(), 1);
    assert_eq!(subdir_res.directives[0].claim_text, "Subdir doc.");
}
