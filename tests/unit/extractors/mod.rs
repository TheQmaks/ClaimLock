use std::fs;

use tempfile::TempDir;

use super::*;
use crate::models::IssueKind;

pub(crate) fn read_utf8_normalized(
    path: &Path,
    target_label: &str,
) -> Result<String, ClaimLockError> {
    read_utf8_normalized_with_limit(path, target_label, DEFAULT_MAX_FILE_BYTES)
}

#[test]
fn test_compute_sig_returns_sha256_prefix_and_32_hex_chars() {
    // Arrange
    let expected_prefix = "sha256:";

    // Act
    let sig = compute_sig("exists");

    // Assert
    assert!(sig.starts_with(expected_prefix));
    assert_eq!(sig.len(), expected_prefix.len() + 32);
    assert!(
        sig[expected_prefix.len()..]
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    );
}

#[test]
fn test_truncate_snapshot_respects_line_and_utf8_byte_caps() {
    // Arrange
    let many_lines = (1..=50)
        .map(|i| format!("line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let cyrillic = "Я".repeat(1200); // 2400 UTF-8 bytes

    // Act
    let (line_cut, line_trunc) =
        truncate_snapshot(&many_lines, MAX_SNAPSHOT_LINES, MAX_SNAPSHOT_BYTES);
    let (byte_cut, byte_trunc) =
        truncate_snapshot(&cyrillic, MAX_SNAPSHOT_LINES, MAX_SNAPSHOT_BYTES);
    let (short_cut, short_trunc) =
        truncate_snapshot("ok\n", MAX_SNAPSHOT_LINES, MAX_SNAPSHOT_BYTES);

    // Assert
    assert!(line_trunc);
    assert_eq!(line_cut.lines().count(), MAX_SNAPSHOT_LINES);
    assert!(byte_trunc);
    assert!(byte_cut.len() <= MAX_SNAPSHOT_BYTES);
    assert!(!short_trunc);
    assert_eq!(short_cut, "ok\n");
}

#[test]
fn test_default_slice_for_config_keys_vs_other_targets() {
    // Arrange & Act & Assert
    assert_eq!(
        default_slice_for("infra/config.yaml", Some("queue.backend")),
        SliceKind::Value
    );
    assert_eq!(
        default_slice_for(".env.example", Some("SQS_QUEUE_URL")),
        SliceKind::Value
    );
    assert_eq!(
        default_slice_for("infra/config.yaml", None),
        SliceKind::Body
    );
    assert_eq!(
        default_slice_for("handler/msg.py", Some("process")),
        SliceKind::Body
    );
    assert_eq!(
        default_slice_for("README.md", Some("intro")),
        SliceKind::Body
    );
}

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
    let a = read_utf8_normalized(&crlf_file, "crlf.txt").unwrap();
    let b = read_utf8_normalized(&lf_file, "lf.txt").unwrap();
    let bin_err = read_utf8_normalized(&bin_file, "img.png").unwrap_err();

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
fn test_extractor_registry_blocks_path_escape_and_read_enforces_size_limit() {
    // Arrange
    let outer = TempDir::new().unwrap();
    let repo = outer.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    fs::write(outer.path().join("secret.txt"), "top secret\n").unwrap();
    let big_file = repo.join("big.txt");
    fs::write(&big_file, "a".repeat(64)).unwrap();

    // Act
    let escape_err = ExtractorRegistry::new()
        .extract(&repo, "../secret.txt", None, SliceKind::Body)
        .unwrap_err();
    let size_err = ExtractorRegistry::with_max_file_bytes(32)
        .extract(&repo, "big.txt", None, SliceKind::Body)
        .unwrap_err();

    // Assert
    assert!(matches!(
        escape_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::InvalidTarget,
            ..
        }
    ));
    assert!(matches!(
        size_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ..
        }
    ));
}

#[test]
fn test_extractor_registry_caches_parsed_file_across_selectors() {
    // Arrange: create Python file with two symbols, extract first, then remove file on disk
    let dir = TempDir::new().unwrap();
    let py = dir.path().join("app.py");
    fs::write(&py, "A = 'first'\nB = 'second'\n").unwrap();
    let mut reg = ExtractorRegistry::new();

    // Act: first extraction parses and caches AST; second uses cached AST without re-reading
    let first = reg
        .extract(dir.path(), "app.py", Some("A"), SliceKind::Value)
        .unwrap();
    fs::remove_file(&py).unwrap();
    let second = reg
        .extract(dir.path(), "app.py", Some("B"), SliceKind::Value)
        .unwrap();

    // Assert
    assert_eq!(first.snapshot.as_deref(), Some("'first'"));
    assert_eq!(second.snapshot.as_deref(), Some("'second'"));

    // clear() forces re-read from disk
    fs::write(&py, "A = 'updated'\n").unwrap();
    reg.clear();
    let refreshed = reg
        .extract(dir.path(), "app.py", Some("A"), SliceKind::Value)
        .unwrap();
    assert_eq!(refreshed.snapshot.as_deref(), Some("'updated'"));
}

#[test]
fn test_whole_file_exists_short_circuits_and_env_ext_dispatch_is_consistent() {
    // Arrange
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("tsconfig.json"),
        "// JSONC comment\n{\n  \"compilerOptions\": {}\n}\n",
    )
    .unwrap();
    fs::write(dir.path().join(".env.js"), "export const PORT = 3000;\n").unwrap();
    fs::write(dir.path().join(".env.json"), "{\"PORT\": 3000}\n").unwrap();
    let mut reg = ExtractorRegistry::new();

    // Act
    let jsonc_exists = reg
        .extract(dir.path(), "tsconfig.json", None, SliceKind::Exists)
        .unwrap();
    let env_js = reg
        .extract(dir.path(), ".env.js", Some("PORT"), SliceKind::Value)
        .unwrap();
    let env_json = reg
        .extract(dir.path(), ".env.json", Some("PORT"), SliceKind::Value)
        .unwrap();

    // Assert
    assert_eq!(jsonc_exists.canonical, "exists");
    assert!(!is_structured_config_path(".env.js"));
    assert_eq!(default_slice_for(".env.js", Some("PORT")), SliceKind::Body);
    assert!(is_structured_config_path(".env.json"));
    assert_eq!(
        default_slice_for(".env.json", Some("PORT")),
        SliceKind::Value
    );
    assert_eq!(env_js.snapshot.as_deref(), Some("3000"));
    assert_eq!(env_json.canonical, "3000");
}

#[cfg(unix)]
#[test]
fn test_registry_clear_invalidates_dir_cache_blocking_symlink_swap() {
    use std::os::unix::fs::symlink;

    // Arrange
    let outside = TempDir::new().unwrap();
    let secret = outside.path().join("secret.py");
    fs::write(&secret, "SECRET = 'nope'\n").unwrap();

    let repo = TempDir::new().unwrap();
    let sub = repo.path().join("src").join("sub");
    fs::create_dir_all(&sub).unwrap();
    fs::write(sub.join("a.py"), "X = 1\n").unwrap();

    let mut reg = ExtractorRegistry::new();
    let first = reg
        .extract(repo.path(), "src/sub/a.py", Some("X"), SliceKind::Value)
        .unwrap();
    assert_eq!(first.snapshot.as_deref(), Some("1"));

    // Act: replace cached directory with an external symlink and clear the registry
    fs::remove_dir_all(&sub).unwrap();
    symlink(outside.path(), &sub).unwrap();
    reg.clear();
    let err = reg
        .extract(
            repo.path(),
            "src/sub/secret.py",
            Some("SECRET"),
            SliceKind::Value,
        )
        .unwrap_err();

    // Assert
    assert!(matches!(
        err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::InvalidTarget,
            ..
        }
    ));
}

#[test]
fn test_truncate_snapshot_snaps_multiline_byte_cap_to_newline_boundary() {
    // Arrange
    let multiline = "alpha line\nbeta second line\ngamma third line";
    let leading_nl = "\nvery long second line";

    // Act: mid-line cap, exact-end-of-line cap, right-after-newline cap, leading-newline cap
    let (mid_cut, mid_trunc) = truncate_snapshot(multiline, MAX_SNAPSHOT_LINES, 16);
    let (exact_cut, exact_trunc) = truncate_snapshot(multiline, MAX_SNAPSHOT_LINES, 27);
    let (after_nl_cut, after_nl_trunc) = truncate_snapshot(multiline, MAX_SNAPSHOT_LINES, 28);
    let (lead_cut, lead_trunc) = truncate_snapshot(leading_nl, MAX_SNAPSHOT_LINES, 6);

    // Assert
    assert!(mid_trunc);
    assert_eq!(mid_cut, "alpha line");
    assert!(exact_trunc);
    assert_eq!(exact_cut, "alpha line\nbeta second line");
    assert!(after_nl_trunc);
    assert_eq!(after_nl_cut, "alpha line\nbeta second line");
    assert!(lead_trunc);
    assert_eq!(lead_cut, "\nvery ");
}

#[test]
fn test_xml_registry_dispatch_default_slice_and_env_xml_disambiguation() {
    // Arrange
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("pom.xml"),
        "<project xmlns=\"http://maven.apache.org/POM/4.0.0\"><version>1.2.3</version></project>\n",
    )
    .unwrap();
    fs::write(
        dir.path().join(".env.xml"),
        "<env><PORT>8080</PORT></env>\n",
    )
    .unwrap();
    let mut reg = ExtractorRegistry::new();

    // Act
    let pom_ver = reg
        .extract(
            dir.path(),
            "pom.xml",
            Some("project.version"),
            SliceKind::Value,
        )
        .unwrap();
    let env_xml_port = reg
        .extract(dir.path(), ".env.xml", Some("env.PORT"), SliceKind::Value)
        .unwrap();

    // Assert
    assert!(is_structured_config_path("pom.xml"));
    assert!(is_structured_config_path(".env.xml"));
    assert_eq!(
        default_slice_for("pom.xml", Some("project.version")),
        SliceKind::Value
    );
    assert_eq!(default_slice_for("pom.xml", None), SliceKind::Body);
    assert_eq!(pom_ver.canonical, "\"1.2.3\"");
    assert_eq!(env_xml_port.canonical, "\"8080\"");
}

#[test]
fn test_truncate_snapshot_guards_leading_blank_and_strips_crlf_cr() {
    // Arrange
    let leading_blank = format!("\n{}", "a".repeat(40));
    let crlf_text = "line one\r\nline two is very long beyond cap\r\n";

    // Act
    let (blank_out, blank_trunc) = truncate_snapshot(&leading_blank, 40, 20);
    let (crlf_out, crlf_trunc) = truncate_snapshot(crlf_text, 40, 20);

    // Assert
    assert!(blank_trunc);
    assert_eq!(blank_out.len(), 20);
    assert!(blank_out.starts_with("\naaa"));
    assert!(crlf_trunc);
    assert_eq!(crlf_out, "line one");
}

#[test]
fn test_extractor_registry_lru_evicts_oldest_and_keeps_recently_used_entries() {
    // Arrange: cache budget fits 2 small files (2 * 1024 = 2048) but not 3 (3072)
    let dir = TempDir::new().unwrap();
    let file_a = dir.path().join("a.txt");
    let file_b = dir.path().join("b.txt");
    let file_c = dir.path().join("c.txt");
    fs::write(&file_a, "alpha\n").unwrap();
    fs::write(&file_b, "beta\n").unwrap();
    fs::write(&file_c, "gamma\n").unwrap();
    let mut reg = ExtractorRegistry::with_limits(DEFAULT_MAX_FILE_BYTES, 2500);

    // Act: load A and B, touch A so B becomes least-recently-used, then load C
    let a1 = reg
        .extract(dir.path(), "a.txt", None, SliceKind::Body)
        .unwrap();
    let b1 = reg
        .extract(dir.path(), "b.txt", None, SliceKind::Body)
        .unwrap();
    let a2 = reg
        .extract(dir.path(), "a.txt", None, SliceKind::Body)
        .unwrap();
    let c1 = reg
        .extract(dir.path(), "c.txt", None, SliceKind::Body)
        .unwrap();

    // Assert: only B was evicted; A and C remain cached under budget
    assert_eq!(a1.canonical, "alpha");
    assert_eq!(b1.canonical, "beta");
    assert_eq!(a2.canonical, "alpha");
    assert_eq!(c1.canonical, "gamma");
    assert_eq!(reg.file_cache.len(), 2);
    assert_eq!(reg.cached_bytes, 2048);

    // Delete all files on disk to verify A and C are served from cache while B was evicted
    fs::remove_file(&file_a).unwrap();
    fs::remove_file(&file_b).unwrap();
    fs::remove_file(&file_c).unwrap();

    let a_cached = reg
        .extract(dir.path(), "a.txt", None, SliceKind::Body)
        .unwrap();
    let c_cached = reg
        .extract(dir.path(), "c.txt", None, SliceKind::Body)
        .unwrap();
    let b_evicted = reg
        .extract(dir.path(), "b.txt", None, SliceKind::Body)
        .unwrap_err();

    assert_eq!(a_cached.canonical, "alpha");
    assert_eq!(c_cached.canonical, "gamma");
    assert!(matches!(
        b_evicted,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ..
        }
    ));
}

#[test]
fn test_extractor_registry_oversized_entry_bypasses_cache_without_wiping_existing() {
    // Arrange: cache budget fits small.txt (1024B) but is smaller than huge.txt (4096B)
    let dir = TempDir::new().unwrap();
    let small = dir.path().join("small.txt");
    let huge = dir.path().join("huge.txt");
    let huge_body = "x".repeat(4096);
    fs::write(&small, "small content\n").unwrap();
    fs::write(&huge, format!("{huge_body}\n")).unwrap();
    let mut reg = ExtractorRegistry::with_limits(DEFAULT_MAX_FILE_BYTES, 2048);

    // Act: populate cache with small.txt, then extract oversized huge.txt transiently
    let small_first = reg
        .extract(dir.path(), "small.txt", None, SliceKind::Body)
        .unwrap();
    let huge_res = reg
        .extract(dir.path(), "huge.txt", None, SliceKind::Body)
        .unwrap();

    // Assert: huge.txt extracted cleanly, did not enter cache, and left small.txt cached
    assert_eq!(small_first.canonical, "small content");
    assert_eq!(huge_res.canonical, huge_body);
    assert_eq!(reg.file_cache.len(), 1);
    assert_eq!(reg.cached_bytes, 1024);

    fs::remove_file(&small).unwrap();
    fs::remove_file(&huge).unwrap();

    let small_still_cached = reg
        .extract(dir.path(), "small.txt", None, SliceKind::Body)
        .unwrap();
    let huge_not_cached = reg
        .extract(dir.path(), "huge.txt", None, SliceKind::Body)
        .unwrap_err();

    assert_eq!(small_still_cached.canonical, "small content");
    assert!(matches!(
        huge_not_cached,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ..
        }
    ));
}

#[test]
fn test_zero_alloc_target_classification_handles_case_and_dotenv_precedence() {
    // Arrange & Act & Assert
    assert_eq!(
        classify_target("App.TSX"),
        TargetKind::Code(LanguageId::Tsx)
    );
    assert_eq!(
        classify_target(".env.JS"),
        TargetKind::Code(LanguageId::JavaScript)
    );
    assert_eq!(
        classify_target("Config.YAML"),
        TargetKind::Structured { is_xml: false }
    );
    assert_eq!(
        classify_target("POM.XML"),
        TargetKind::Structured { is_xml: true }
    );
    assert_eq!(
        classify_target(".env.JSON"),
        TargetKind::Structured { is_xml: false }
    );
    assert_eq!(
        classify_target(".env.XML"),
        TargetKind::Structured { is_xml: true }
    );
    assert_eq!(classify_target(".env"), TargetKind::DotEnv);
    assert_eq!(classify_target("deploy/.env.local"), TargetKind::DotEnv);
    assert_eq!(classify_target("README.MDX"), TargetKind::Markdown);
    assert_eq!(classify_target("Makefile"), TargetKind::Text);

    assert!(is_structured_config_path("Config.YAML"));
    assert!(is_structured_config_path(".env.local"));
    assert!(!is_structured_config_path(".env.JS"));
    assert!(!is_structured_config_path("README.MD"));
    assert!(is_markdown_path("docs/GUIDE.MDX"));
    assert!(!is_markdown_path("Makefile"));
}

#[test]
fn test_extract_many_for_target_file_batches_queries_and_fans_out_invalid_path_errors() {
    // Arrange
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("app.py"), "A = 'first'\nB = 'second'\n").unwrap();
    let canon_root = canonicalize_repo_root(dir.path()).unwrap();
    let dir_cache = VerifiedDirCache::new();
    let valid_queries: Vec<TargetQuery> = vec![
        (None, SliceKind::Exists),
        (Some("A".to_owned()), SliceKind::Value),
        (Some("B".to_owned()), SliceKind::Value),
        (Some("MISSING".to_owned()), SliceKind::Value),
        (None, SliceKind::Signature),
    ];
    let escape_queries: Vec<TargetQuery> = vec![
        (None, SliceKind::Exists),
        (Some("A".to_owned()), SliceKind::Value),
        (Some("B".to_owned()), SliceKind::Body),
    ];

    // Act
    let no_mounts = RepoMounts::default();
    let batch = extract_many_for_target_file(
        &canon_root,
        &no_mounts,
        "app.py",
        &valid_queries,
        DEFAULT_MAX_FILE_BYTES,
        &dir_cache,
    );
    let escaped = extract_many_for_target_file(
        &canon_root,
        &no_mounts,
        "../escape.py",
        &escape_queries,
        DEFAULT_MAX_FILE_BYTES,
        &dir_cache,
    );

    // Assert: valid batch preserves query order and isolates per-query errors
    assert_eq!(batch.len(), 5);
    assert_eq!(batch[0].0, ("app.py".to_owned(), None, SliceKind::Exists));
    assert_eq!(batch[0].1.as_ref().unwrap().sig, compute_sig("exists"));
    assert_eq!(batch[0].1.as_ref().unwrap().snapshot, None);
    assert_eq!(
        batch[1].0,
        ("app.py".to_owned(), Some("A".to_owned()), SliceKind::Value)
    );
    assert_eq!(
        batch[1].1.as_ref().unwrap().snapshot.as_deref(),
        Some("'first'")
    );
    assert_eq!(
        batch[2].0,
        ("app.py".to_owned(), Some("B".to_owned()), SliceKind::Value)
    );
    assert_eq!(
        batch[2].1.as_ref().unwrap().snapshot.as_deref(),
        Some("'second'")
    );
    assert_eq!(
        batch[3].0,
        (
            "app.py".to_owned(),
            Some("MISSING".to_owned()),
            SliceKind::Value
        )
    );
    assert!(matches!(
        &batch[3].1,
        Err((IssueKind::Broken, detail)) if detail.contains("not found")
    ));
    assert_eq!(
        batch[4].0,
        ("app.py".to_owned(), None, SliceKind::Signature)
    );
    assert!(matches!(&batch[4].1, Err((IssueKind::UnsupportedSlice, _))));

    // Assert: invalid path fans out the same InvalidTarget error across all queries
    assert_eq!(escaped.len(), 3);
    let first_err = escaped[0].1.as_ref().unwrap_err();
    assert_eq!(first_err.0, IssueKind::InvalidTarget);
    for (idx, (sel, slice)) in escape_queries.iter().enumerate() {
        assert_eq!(
            escaped[idx].0,
            ("../escape.py".to_owned(), sel.clone(), *slice)
        );
        assert_eq!(escaped[idx].1.as_ref().unwrap_err(), first_err);
    }
}

#[test]
fn test_cached_error_reused_across_queries_on_same_broken_file() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let broken_path = dir.path().join("broken.json");
    fs::write(&broken_path, "{invalid json").unwrap();
    let canon_root = canonicalize_repo_root(dir.path()).unwrap();
    let dir_cache = VerifiedDirCache::new();
    let batch_queries: Vec<TargetQuery> = vec![
        (Some("a".to_owned()), SliceKind::Value),
        (Some("b".to_owned()), SliceKind::Value),
        (Some("c".to_owned()), SliceKind::Signature),
        (None, SliceKind::Exists),
    ];

    // Act: batch extraction loads once, caches CachedFile::Error, and reuses it on subsequent queries
    let batch = extract_many_for_target_file(
        &canon_root,
        &RepoMounts::default(),
        "broken.json",
        &batch_queries,
        DEFAULT_MAX_FILE_BYTES,
        &dir_cache,
    );

    // Assert: batch reuse + slice validation + whole-file exists short-circuit
    assert_eq!(batch.len(), 4);
    let err_a = batch[0].1.as_ref().unwrap_err();
    let err_b = batch[1].1.as_ref().unwrap_err();
    assert_eq!(err_a.0, IssueKind::Broken);
    assert!(err_a.1.contains("invalid JSON"), "got: {}", err_a.1);
    assert_eq!(err_b, err_a);
    assert!(matches!(&batch[2].1, Err((IssueKind::UnsupportedSlice, _))));
    assert_eq!(batch[3].1.as_ref().unwrap().sig, compute_sig("exists"));
    assert_eq!(batch[3].1.as_ref().unwrap().snapshot, None);

    // Act: ExtractorRegistry caches the parse error across distinct selectors until clear()
    let mut reg = ExtractorRegistry::new();
    let first_err = reg
        .extract(dir.path(), "broken.json", Some("first"), SliceKind::Value)
        .unwrap_err();
    fs::write(&broken_path, r#"{"first": 1, "second": 2}"#).unwrap();
    let cached_second_err = reg
        .extract(dir.path(), "broken.json", Some("second"), SliceKind::Value)
        .unwrap_err();
    reg.clear();
    let refreshed = reg
        .extract(dir.path(), "broken.json", Some("second"), SliceKind::Value)
        .unwrap();

    // Assert: cached error preserved across disk fix with updated target label, cleared after clear()
    let (d1, d2) = match (&first_err, &cached_second_err) {
        (
            ClaimLockError::TargetResolution {
                kind: IssueKind::Broken,
                target: t1,
                detail: d1,
            },
            ClaimLockError::TargetResolution {
                kind: IssueKind::Broken,
                target: t2,
                detail: d2,
            },
        ) => {
            assert_eq!(t1, "broken.json#first");
            assert_eq!(t2, "broken.json#second");
            (d1.as_str(), d2.as_str())
        }
        other => panic!("expected Broken TargetResolution errors, got {other:?}"),
    };
    assert!(d1.contains("invalid JSON"), "got: {d1}");
    assert_eq!(d2, d1);
    assert_eq!(refreshed.canonical, "2");
}

fn make_aliased_yaml(payload: &str, alias_count: usize) -> String {
    let mut yaml = format!("base: &b \"{payload}\"\nitems:\n");
    for _ in 0..alias_count {
        yaml.push_str("  - *b\n");
    }
    yaml
}

#[test]
fn test_extractor_registry_bypasses_cache_for_expanded_yaml_exceeding_budget() {
    // Arrange: raw YAML is < 2 KiB, but 20 aliases of a 1 KiB payload expand past the 16 KiB cache budget.
    let dir = TempDir::new().unwrap();
    let payload = "A".repeat(1024);
    let bypass_yaml = make_aliased_yaml(&payload, 20);
    assert!(bypass_yaml.len() < 2048);

    let small = dir.path().join("small.txt");
    let bypass_path = dir.path().join("bypass.yaml");
    fs::write(&small, "small\n").unwrap();
    fs::write(&bypass_path, &bypass_yaml).unwrap();

    // Act
    let mut reg = ExtractorRegistry::with_limits(DEFAULT_MAX_FILE_BYTES, 16 * 1024);
    let small_ev = reg
        .extract(dir.path(), "small.txt", None, SliceKind::Body)
        .unwrap();
    let bypass_ev = reg
        .extract(
            dir.path(),
            "bypass.yaml",
            Some("items[0]"),
            SliceKind::Value,
        )
        .unwrap();

    // Assert: bypass.yaml did not enter the cache or evict small.txt
    assert_eq!(small_ev.canonical, "small");
    assert_eq!(bypass_ev.canonical, format!("\"{payload}\""));
    assert_eq!(reg.file_cache.len(), 1);
    assert_eq!(reg.cached_bytes, 1024);

    fs::remove_file(&small).unwrap();
    fs::remove_file(&bypass_path).unwrap();
    assert_eq!(
        reg.extract(dir.path(), "small.txt", None, SliceKind::Body)
            .unwrap()
            .canonical,
        "small"
    );
    assert!(matches!(
        reg.extract(
            dir.path(),
            "bypass.yaml",
            Some("items[0]"),
            SliceKind::Value
        ),
        Err(ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ..
        })
    ));
}

#[test]
fn test_extractor_registry_evicts_older_entries_using_expanded_yaml_bytes() {
    // Arrange: raw YAML is < 2 KiB, but 10 aliases expand to ~11.5 KiB inside a 13 KiB cache budget.
    let dir = TempDir::new().unwrap();
    let payload = "A".repeat(1024);
    let evict_yaml = make_aliased_yaml(&payload, 10);
    assert!(evict_yaml.len() < 2048);

    let file_a = dir.path().join("a.txt");
    let file_b = dir.path().join("b.txt");
    let file_c = dir.path().join("c.txt");
    let evict_path = dir.path().join("evict.yaml");
    fs::write(&file_a, "alpha\n").unwrap();
    fs::write(&file_b, "beta\n").unwrap();
    fs::write(&file_c, "gamma\n").unwrap();
    fs::write(&evict_path, &evict_yaml).unwrap();

    let mut reg = ExtractorRegistry::with_limits(DEFAULT_MAX_FILE_BYTES, 13 * 1024);
    reg.extract(dir.path(), "a.txt", None, SliceKind::Body)
        .unwrap();
    reg.extract(dir.path(), "b.txt", None, SliceKind::Body)
        .unwrap();
    reg.extract(dir.path(), "c.txt", None, SliceKind::Body)
        .unwrap();
    assert_eq!(reg.cached_bytes, 3072);

    // Act
    let evict_ev = reg
        .extract(dir.path(), "evict.yaml", Some("items[9]"), SliceKind::Value)
        .unwrap();

    // Assert: expanded byte weight evicted a.txt and b.txt while retaining c.txt and evict.yaml
    assert_eq!(evict_ev.canonical, format!("\"{payload}\""));
    assert_eq!(reg.file_cache.len(), 2);
    assert!(reg.cached_bytes > 11 * 1024);
    assert!(reg.cached_bytes <= 13 * 1024);

    fs::remove_file(&file_a).unwrap();
    fs::remove_file(&file_b).unwrap();
    fs::remove_file(&file_c).unwrap();
    fs::remove_file(&evict_path).unwrap();
    for evicted in ["a.txt", "b.txt"] {
        assert!(matches!(
            reg.extract(dir.path(), evicted, None, SliceKind::Body),
            Err(ClaimLockError::TargetResolution {
                kind: IssueKind::Broken,
                ..
            })
        ));
    }
    assert_eq!(
        reg.extract(dir.path(), "c.txt", None, SliceKind::Body)
            .unwrap()
            .canonical,
        "gamma"
    );
    assert_eq!(
        reg.extract(dir.path(), "evict.yaml", Some("items[0]"), SliceKind::Value)
            .unwrap()
            .canonical,
        format!("\"{payload}\"")
    );
}

#[test]
fn test_whole_file_code_signature_and_value_rejected_pre_io_without_caching() {
    // Arrange
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("syntax_err.rs"), "pub fn broken( {\n").unwrap();
    let canon_root = canonicalize_repo_root(dir.path()).unwrap();
    let dir_cache = VerifiedDirCache::new();
    let mut reg = ExtractorRegistry::new();

    // Act: single ExtractorRegistry::extract on missing and syntax-error code files
    let missing_sig = reg
        .extract(dir.path(), "missing.rs", None, SliceKind::Signature)
        .unwrap_err();
    let missing_val = reg
        .extract(dir.path(), "missing.rs", None, SliceKind::Value)
        .unwrap_err();
    let syntax_val = reg
        .extract(dir.path(), "syntax_err.rs", None, SliceKind::Value)
        .unwrap_err();
    let syntax_sig = reg
        .extract(dir.path(), "syntax_err.rs", None, SliceKind::Signature)
        .unwrap_err();

    // Assert: rejected as UnsupportedSlice pre-I/O and never inserted into LRU cache
    for err in [missing_sig, missing_val, syntax_val, syntax_sig] {
        assert!(matches!(
            err,
            ClaimLockError::TargetResolution {
                kind: IssueKind::UnsupportedSlice,
                ..
            }
        ));
    }
    assert!(reg.file_cache.is_empty());
    assert_eq!(reg.cached_bytes, 0);

    // Act: batch extract_many_for_target_file rejects pre-I/O while preserving Broken for Body
    let no_mounts = RepoMounts::default();
    let missing_batch = extract_many_for_target_file(
        &canon_root,
        &no_mounts,
        "missing.rs",
        &[
            (None, SliceKind::Signature),
            (None, SliceKind::Value),
            (None, SliceKind::Body),
        ],
        DEFAULT_MAX_FILE_BYTES,
        &dir_cache,
    );
    let syntax_batch = extract_many_for_target_file(
        &canon_root,
        &no_mounts,
        "syntax_err.rs",
        &[
            (None, SliceKind::Value),
            (None, SliceKind::Signature),
            (None, SliceKind::Body),
        ],
        DEFAULT_MAX_FILE_BYTES,
        &dir_cache,
    );

    // Assert
    assert!(matches!(
        &missing_batch[0].1,
        Err((IssueKind::UnsupportedSlice, _))
    ));
    assert!(matches!(
        &missing_batch[1].1,
        Err((IssueKind::UnsupportedSlice, _))
    ));
    assert!(matches!(&missing_batch[2].1, Err((IssueKind::Broken, _))));

    assert!(matches!(
        &syntax_batch[0].1,
        Err((IssueKind::UnsupportedSlice, _))
    ));
    assert!(matches!(
        &syntax_batch[1].1,
        Err((IssueKind::UnsupportedSlice, _))
    ));
    assert!(matches!(&syntax_batch[2].1, Err((IssueKind::Broken, _))));
}

#[test]
fn test_extract_with_verified_root_reuses_caller_caches_and_shares_file_cache() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let sub = dir.path().join("pkg");
    fs::create_dir_all(&sub).unwrap();
    let py = sub.join("app.py");
    fs::write(&py, "A = 'one'\nB = 'two'\n").unwrap();
    let canon_root = canonicalize_repo_root(dir.path()).unwrap();
    let dir_cache = VerifiedDirCache::new();
    let mut reg = ExtractorRegistry::new();

    // Act: pre-I/O unsupported slice still bypasses cache; valid extraction populates file_cache
    let no_mounts = RepoMounts::default();
    let unsupported = reg
        .extract_with_verified_root(
            &canon_root,
            &no_mounts,
            &dir_cache,
            "pkg/missing.rs",
            None,
            SliceKind::Signature,
        )
        .unwrap_err();
    let first = reg
        .extract_with_verified_root(
            &canon_root,
            &no_mounts,
            &dir_cache,
            "pkg/app.py",
            Some("A"),
            SliceKind::Value,
        )
        .unwrap();
    fs::remove_file(&py).unwrap();
    let second = reg
        .extract_with_verified_root(
            &canon_root,
            &no_mounts,
            &dir_cache,
            "pkg/app.py",
            Some("B"),
            SliceKind::Value,
        )
        .unwrap();

    // Assert: caller's canonical_root was reused without populating reg.canonical_roots
    assert!(matches!(
        unsupported,
        ClaimLockError::TargetResolution {
            kind: IssueKind::UnsupportedSlice,
            ..
        }
    ));
    assert!(reg.canonical_roots.is_empty());
    assert_eq!(reg.file_cache.len(), 1);
    assert_eq!(first.snapshot.as_deref(), Some("'one'"));
    assert_eq!(second.snapshot.as_deref(), Some("'two'"));
}

#[test]
fn test_extract_rejects_directory_and_invalid_utf8_without_nul_bytes() {
    // Arrange
    let dir = TempDir::new().unwrap();
    fs::create_dir_all(dir.path().join("subdir")).unwrap();
    fs::write(dir.path().join("bad_utf8.txt"), b"hello \xff\xfe world\n").unwrap();
    let mut reg = ExtractorRegistry::new();

    // Act: directory rejected for both Exists and Body slices
    let dir_exists_err = reg
        .extract(dir.path(), "subdir", None, SliceKind::Exists)
        .unwrap_err();
    let dir_body_err = reg
        .extract(dir.path(), "subdir", None, SliceKind::Body)
        .unwrap_err();
    // Act: non-UTF-8 without NUL bypasses binary check and hits UTF-8 error
    let utf8_err = reg
        .extract(dir.path(), "bad_utf8.txt", None, SliceKind::Body)
        .unwrap_err();

    // Assert
    for err in [&dir_exists_err, &dir_body_err] {
        assert!(matches!(
            err,
            ClaimLockError::TargetResolution {
                kind: IssueKind::Broken,
                detail,
                ..
            } if detail.contains("not a regular file")
        ));
    }
    assert!(matches!(
        utf8_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            detail,
            ..
        } if detail.contains("valid UTF-8")
    ));
}

#[cfg(unix)]
#[test]
fn test_open_target_file_and_extract_reject_fifo_without_blocking() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let fifo = dir.path().join("pipe.txt");
    crate::config::tests::create_fifo(&fifo);
    let mut reg = ExtractorRegistry::new();

    // Act: direct open_target_file uses O_NONBLOCK (returns immediately without writer)
    let opened = open_target_file(&fifo).unwrap();
    let opened_meta = opened.metadata().unwrap();
    let extract_err = reg
        .extract(dir.path(), "pipe.txt", None, SliceKind::Body)
        .unwrap_err();

    // Assert
    assert!(!opened_meta.file_type().is_file());
    assert!(matches!(
        extract_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            detail,
            ..
        } if detail.contains("not a regular file")
    ));
}

#[test]
fn test_make_evidence_self_computes_sig_and_bounded_snapshot_without_losing_canonical() {
    // Arrange
    let short = "import:a\nimport:b".to_owned();
    let long = (0..100)
        .map(|i| format!("import:pkg_{i}"))
        .collect::<Vec<_>>()
        .join("\n");

    // Act
    let short_ev = make_evidence_self(short.clone());
    let long_ev = make_evidence_self(long.clone());

    // Assert
    assert_eq!(short_ev.canonical, short);
    assert_eq!(short_ev.sig, compute_sig(&short));
    assert_eq!(short_ev.snapshot.as_deref(), Some(short.as_str()));
    assert!(!short_ev.snapshot_truncated);

    assert_eq!(long_ev.canonical, long);
    assert_eq!(long_ev.sig, compute_sig(&long));
    assert!(long_ev.snapshot_truncated);
    assert_eq!(
        long_ev.snapshot.as_deref().unwrap().lines().count(),
        MAX_SNAPSHOT_LINES
    );
}

#[test]
fn test_with_max_file_bytes_scales_cache_budget_for_large_files() {
    // Arrange: custom max_file_bytes above 16 MiB scales cache budget to 4 * max_file_bytes
    let small_reg = ExtractorRegistry::with_max_file_bytes(1024 * 1024);
    let large_limit = 20 * 1024 * 1024;
    let mut large_reg = ExtractorRegistry::with_max_file_bytes(large_limit);
    let dir = TempDir::new().unwrap();
    let py_path = dir.path().join("big.py");
    let mut content = String::with_capacity(17 * 1024 * 1024);
    content.push_str("A = 1\nB = 2\n# ");
    content.push_str(&"x".repeat(16 * 1024 * 1024 + 1024));
    content.push('\n');
    fs::write(&py_path, &content).unwrap();

    // Act: weight is 4 * len > 64 MiB default MAX_CACHE_BYTES, yet <= scaled 80 MiB budget
    let first = large_reg
        .extract(dir.path(), "big.py", Some("A"), SliceKind::Value)
        .unwrap();
    fs::remove_file(&py_path).unwrap();
    let second = large_reg
        .extract(dir.path(), "big.py", Some("B"), SliceKind::Value)
        .unwrap();

    // Assert
    assert_eq!(small_reg.max_cache_bytes, MAX_CACHE_BYTES);
    assert_eq!(large_reg.max_cache_bytes, large_limit * 4);
    assert_eq!(large_reg.file_cache.len(), 1);
    assert!(large_reg.cached_bytes > MAX_CACHE_BYTES);
    assert_eq!(first.canonical, "1");
    assert_eq!(second.canonical, "2");
}
