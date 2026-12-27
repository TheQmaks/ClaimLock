use std::fmt::Write as _;
use std::fs;
use std::time::{Duration, Instant};

use tempfile::TempDir;

use super::*;
use crate::extractors::markdown_text::tests::MarkdownExtractor;
use crate::models::IssueKind;

#[test]
fn test_markdown_section_extraction_skips_fenced_headings_and_normalizes_crlf() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let md_lf = dir.path().join("arch.md");
    let md_crlf = dir.path().join("arch_crlf.md");
    let content = concat!(
        "# Architecture\n\n",
        "## Message Queue (SQS)\n",
        "Uses SQS.\n",
        "```bash\n",
        "## Fake Heading Inside Fence\n",
        "echo hi\n",
        "```\n\n",
        "## Storage\n",
        "Postgres.\n",
    );
    fs::write(&md_lf, content).unwrap();
    fs::write(&md_crlf, content.replace('\n', "\r\n")).unwrap();

    // Act
    let r_lf = MarkdownExtractor::extract(
        &md_lf,
        "arch.md",
        Some("message-queue-sqs"),
        SliceKind::Body,
    )
    .unwrap();
    let r_crlf = MarkdownExtractor::extract(
        &md_crlf,
        "arch_crlf.md",
        Some("message-queue-sqs"),
        SliceKind::Body,
    )
    .unwrap();

    // Assert
    assert_eq!(r_lf.sig, r_crlf.sig);
    assert!(r_lf.canonical.contains("Uses SQS."));
    assert!(r_lf.canonical.contains("echo hi"));
    assert!(!r_lf.canonical.contains("Postgres."));
}

#[test]
fn test_markdown_duplicate_heading_is_ambiguous_unless_hierarchical() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let md = dir.path().join("guide.md");
    fs::write(
        &md,
        "# Backend\n## Configuration\nBackend cfg.\n# Worker\n## Configuration\nWorker cfg.\n",
    )
    .unwrap();

    // Act
    let amb = MarkdownExtractor::extract(&md, "guide.md", Some("configuration"), SliceKind::Body)
        .unwrap_err();
    let back = MarkdownExtractor::extract(
        &md,
        "guide.md",
        Some("backend/configuration"),
        SliceKind::Body,
    )
    .unwrap();
    let work = MarkdownExtractor::extract(
        &md,
        "guide.md",
        Some("worker/configuration"),
        SliceKind::Body,
    )
    .unwrap();

    // Assert
    assert!(matches!(
        amb,
        ClaimLockError::TargetResolution {
            kind: IssueKind::AmbiguousTarget,
            ..
        }
    ));
    assert!(back.canonical.contains("Backend cfg."));
    assert!(!back.canonical.contains("Worker cfg."));
    assert!(work.canonical.contains("Worker cfg."));
}

#[test]
fn test_markdown_headings_ignore_indented_code_blocks_and_four_space_fences() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let md = dir.path().join("doc.md");
    fs::write(
        &md,
        concat!(
            "# Real Section\n\n",
            "    ## Indented Code Heading\n",
            "    echo hi\n\n",
            "    ```\n",
            "Body after indented fence example.\n\n",
            "## Next Section\n",
            "Next body.\n",
        ),
    )
    .unwrap();

    // Act
    let indented = MarkdownExtractor::extract(
        &md,
        "doc.md",
        Some("indented-code-heading"),
        SliceKind::Body,
    );
    let next =
        MarkdownExtractor::extract(&md, "doc.md", Some("next-section"), SliceKind::Body).unwrap();

    // Assert
    assert!(matches!(
        indented,
        Err(ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ..
        })
    ));
    assert!(next.canonical.contains("Next body."));
}

#[test]
fn test_markdown_zero_copy_heading_slicing_no_trailing_newline_and_crlf() {
    // Arrange: multibyte UTF-8 heading, intermediate section, and last heading with no trailing LF
    let dir = TempDir::new().unwrap();
    let md_lf = dir.path().join("no_eof_nl.md");
    let md_crlf = dir.path().join("no_eof_nl_crlf.md");
    let content =
        "# Привет мир\nВведение 🚀.\n## Middle\nMiddle line.\n## Tail No Newline\nLast line";
    fs::write(&md_lf, content).unwrap();
    fs::write(&md_crlf, content.replace('\n', "\r\n")).unwrap();

    let single_tail = dir.path().join("single_tail.md");
    fs::write(&single_tail, "# First\nBody.\n## Bare Tail").unwrap();

    // Act
    let tail_lf = MarkdownExtractor::extract(
        &md_lf,
        "no_eof_nl.md",
        Some("tail-no-newline"),
        SliceKind::Body,
    )
    .unwrap();
    let tail_crlf = MarkdownExtractor::extract(
        &md_crlf,
        "no_eof_nl_crlf.md",
        Some("tail-no-newline"),
        SliceKind::Body,
    )
    .unwrap();
    let middle_section =
        MarkdownExtractor::extract(&md_lf, "no_eof_nl.md", Some("middle"), SliceKind::Body)
            .unwrap();
    let utf8_lf =
        MarkdownExtractor::extract(&md_lf, "no_eof_nl.md", Some("привет-мир"), SliceKind::Body)
            .unwrap();
    let bare_tail = MarkdownExtractor::extract(
        &single_tail,
        "single_tail.md",
        Some("bare-tail"),
        SliceKind::Body,
    )
    .unwrap();

    // Assert
    assert_eq!(tail_lf.canonical, "## Tail No Newline\nLast line");
    assert_eq!(tail_lf.canonical, tail_crlf.canonical);
    assert_eq!(tail_lf.sig, tail_crlf.sig);
    assert_eq!(middle_section.canonical, "## Middle\nMiddle line.");
    assert_eq!(utf8_lf.canonical, content);
    assert_eq!(bare_tail.canonical, "## Bare Tail");
}

#[test]
fn test_markdown_large_h1_with_many_h2_avoids_quadratic_hierarchy_cloning() {
    // Arrange: 100 KB H1 title + 2,000 H2 sections + secondary H1 with colliding H2 & nested H3
    let huge_h1 = "a".repeat(100_000);
    let mut doc = String::with_capacity(huge_h1.len() + 2_000 * 32 + 128);
    writeln!(doc, "# {huge_h1}").unwrap();
    for i in 0..2_000 {
        writeln!(doc, "## Section {i}\nBody {i}.").unwrap();
    }
    doc.push_str("# Secondary\n## Section 0\nSecondary body 0.\n### Deep Leaf\nDeep body.\n");

    // Act
    let start = Instant::now();
    let lines: Vec<&str> = doc.split('\n').collect();
    let headings = collect_markdown_headings(&lines);
    let extract =
        |sel: &str| extract_from_markdown(&doc, &headings, Some(sel), SliceKind::Body, "large.md");
    let first_under_huge = extract(&format!("{huge_h1}/section-0")).unwrap();
    let last_under_huge = extract(&format!("{huge_h1}/section-1999")).unwrap();
    let secondary_sec = extract("secondary/section-0").unwrap();
    let deep_suffix = extract("section-0/deep-leaf").unwrap();
    let deep_full = extract("secondary/section-0/deep-leaf").unwrap();
    let wrong_parent = extract("other/section-0/deep-leaf");
    let ambiguous = extract("section-0");
    let elapsed = start.elapsed();

    // Assert: parent_idx tree structure with zero hierarchy cloning
    assert_eq!(headings.headings.len(), 2_004);
    assert_eq!(headings.headings[0].parent_idx, None);
    assert_eq!(headings.headings[1].parent_idx, Some(0));
    assert_eq!(headings.headings[2_000].parent_idx, Some(0));
    assert_eq!(headings.headings[2_001].parent_idx, None);
    assert_eq!(headings.headings[2_002].parent_idx, Some(2_001));
    assert_eq!(headings.headings[2_003].parent_idx, Some(2_002));
    assert!(!heading_matches_path(&headings.headings, 2_003, &[]));

    // Assert: exact hierarchical path matching, ambiguity detection, and O(N) performance
    assert_eq!(first_under_huge.canonical, "## Section 0\nBody 0.");
    assert_eq!(last_under_huge.canonical, "## Section 1999\nBody 1999.");
    assert_eq!(
        secondary_sec.canonical,
        "## Section 0\nSecondary body 0.\n### Deep Leaf\nDeep body."
    );
    assert_eq!(deep_suffix.canonical, "### Deep Leaf\nDeep body.");
    assert_eq!(deep_full.canonical, "### Deep Leaf\nDeep body.");
    assert!(matches!(
        wrong_parent,
        Err(ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ..
        })
    ));
    assert!(matches!(
        ambiguous,
        Err(ClaimLockError::TargetResolution {
            kind: IssueKind::AmbiguousTarget,
            ..
        })
    ));
    assert!(
        elapsed < Duration::from_secs(2),
        "expected O(N) heading collection & matching, took {elapsed:?}"
    );
}

#[test]
fn test_markdown_ambiguous_lines_capped_and_leaf_slug_lookup_scales_linearly() {
    // Arrange: 500 duplicate headings + 10,000 unique headings
    let mut doc = String::with_capacity(500 * 5 + 10_000 * 10);
    for _ in 0..500 {
        doc.push_str("# dup\n");
    }
    for i in 0..10_000 {
        writeln!(doc, "# h{i}").unwrap();
    }
    let lines: Vec<&str> = doc.split('\n').collect();
    let index = collect_markdown_headings(&lines);

    // Act: ambiguous lookup + 2,000 distinct unique lookups
    let amb_err =
        extract_from_markdown(&doc, &index, Some("dup"), SliceKind::Body, "t.md#dup").unwrap_err();
    let start = Instant::now();
    for i in (0..10_000).step_by(5) {
        let sel = format!("h{i}");
        let res =
            extract_from_markdown(&doc, &index, Some(&sel), SliceKind::Exists, "t.md").unwrap();
        assert_eq!(res.canonical, "exists");
    }
    let elapsed = start.elapsed();

    // Assert: ambiguous diagnostic capped at MAX_AMBIGUOUS_LINE_SAMPLES + "(and 490 more)"
    let ClaimLockError::TargetResolution {
        kind: IssueKind::AmbiguousTarget,
        detail,
        ..
    } = amb_err
    else {
        panic!("expected AmbiguousTarget, got {amb_err:?}");
    };
    assert!(
        detail.contains("lines 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, ... (and 490 more)"),
        "unexpected detail: {detail}"
    );
    assert!(
        detail.len() < 256,
        "detail too long: {} bytes",
        detail.len()
    );
    assert!(
        elapsed < Duration::from_millis(200),
        "2,000 heading lookups across 10,500 headings took too long: {elapsed:?}"
    );
}

#[test]
fn test_markdown_hierarchical_queries_over_many_shared_leaf_headings_stay_o1() {
    // Arrange: 20,000 top-level `# a` headings + nested `# unique-parent` -> `## a` +
    // duplicate `# dup-parent` -> `## a` (twice) + `# existing` (present in slug_ids).
    let mut doc = String::with_capacity(20_000 * 4 + 256);
    for _ in 0..20_000 {
        doc.push_str("# a\n");
    }
    doc.push_str("# unique-parent\n## a\nUnique body.\n");
    doc.push_str("# dup-parent\n## a\nFirst dup.\n# dup-parent\n## a\nSecond dup.\n");
    doc.push_str("# existing\nExisting body.\n");
    let lines: Vec<&str> = doc.split('\n').collect();
    let index = collect_markdown_headings(&lines);

    // Act: 2,000 missing hierarchical queries with both unknown and known parent slugs
    let start = Instant::now();
    for i in 0..1_500 {
        let sel = format!("missing{i}/a");
        let err =
            extract_from_markdown(&doc, &index, Some(&sel), SliceKind::Body, "t.md").unwrap_err();
        assert!(matches!(
            err,
            ClaimLockError::TargetResolution {
                kind: IssueKind::Broken,
                ..
            }
        ));
    }
    for _ in 0..500 {
        let err = extract_from_markdown(&doc, &index, Some("existing/a"), SliceKind::Body, "t.md")
            .unwrap_err();
        assert!(matches!(
            err,
            ClaimLockError::TargetResolution {
                kind: IssueKind::Broken,
                ..
            }
        ));
    }
    let unique = extract_from_markdown(
        &doc,
        &index,
        Some("unique-parent/a"),
        SliceKind::Body,
        "t.md",
    )
    .unwrap();
    let dup = extract_from_markdown(&doc, &index, Some("dup-parent/a"), SliceKind::Body, "t.md")
        .unwrap_err();
    let too_deep = extract_from_markdown(
        &doc,
        &index,
        Some("p1/p2/p3/p4/p5/p6/a"),
        SliceKind::Body,
        "t.md",
    )
    .unwrap_err();
    let elapsed = start.elapsed();

    // Assert
    assert_eq!(unique.canonical, "## a\nUnique body.");
    assert!(matches!(
        dup,
        ClaimLockError::TargetResolution {
            kind: IssueKind::AmbiguousTarget,
            ..
        }
    ));
    assert!(matches!(
        too_deep,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ..
        }
    ));
    assert!(
        elapsed < Duration::from_millis(300),
        "2,000 hierarchical lookups across 20,000 shared leaf headings took too long: {elapsed:?}"
    );
}

#[test]
fn test_markdown_cached_file_memoizes_distinct_raw_selector_variants() {
    // Arrange: large section queried via 500 distinct punctuation/case raw selector variants
    let body = "Line content with trailing spaces   \n".repeat(4_000);
    let doc = format!("# Section Title\n{body}");
    let cached = MarkdownCachedFile::new(doc);

    // Act
    let expected = CompactEvidence::from(
        cached
            .extract(
                Some("section-title"),
                SliceKind::Body,
                "doc.md#section-title",
            )
            .unwrap(),
    );
    let start = Instant::now();
    for i in 0..500 {
        let raw_sel = format!("Section Title{}", "!".repeat(i % 16 + 1));
        let compact = cached
            .extract_compact(Some(&raw_sel), SliceKind::Body, "doc.md")
            .unwrap();
        assert_eq!(compact, expected);
    }
    let elapsed = start.elapsed();

    // Assert: all 500 distinct raw selectors coalesced onto a single canonical heading memo entry
    assert_eq!(
        cached
            .memo
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len(),
        1
    );
    assert!(
        elapsed < Duration::from_millis(200),
        "500 aliased Markdown selector lookups took too long: {elapsed:?}"
    );
}

#[test]
fn test_markdown_headings_do_not_hide_sections_after_unclosed_html_comment_on_atx_heading() {
    // Arrange (Pass 40 #9)
    let dir = TempDir::new().unwrap();
    let md = dir.path().join("atx_unclosed.md");
    fs::write(
        &md,
        concat!(
            "# First <!-- unclosed\n",
            "First body.\n",
            "## Second <!-- inline closed -->\n",
            "Second body.\n",
            "- # List ATX <!-- unclosed\n",
            "## Third\n",
            "Third body.\n",
            "<!--\n",
            "## Commented Out\n",
            "-->\n",
            "## Fourth\n",
            "Fourth body.\n",
        ),
    )
    .unwrap();

    // Act
    let second =
        MarkdownExtractor::extract(&md, "atx_unclosed.md", Some("second"), SliceKind::Body)
            .unwrap();
    let third =
        MarkdownExtractor::extract(&md, "atx_unclosed.md", Some("third"), SliceKind::Body).unwrap();
    let commented = MarkdownExtractor::extract(
        &md,
        "atx_unclosed.md",
        Some("commented-out"),
        SliceKind::Body,
    );
    let fourth =
        MarkdownExtractor::extract(&md, "atx_unclosed.md", Some("fourth"), SliceKind::Body)
            .unwrap();

    // Assert
    assert!(second.canonical.contains("Second body."));
    assert!(third.canonical.contains("Third body."));
    assert!(matches!(
        commented,
        Err(ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ..
        })
    ));
    assert!(fourth.canonical.contains("Fourth body."));
}

#[test]
fn test_markdown_pass41_abrupt_comments_in_headings_and_blockquote_resets() {
    // Arrange (Pass 41 #8 & #9)
    let dir = TempDir::new().unwrap();
    let md = dir.path().join("p41.md");
    fs::write(
        &md,
        concat!(
            "> <!-- unclosed inside quote\n\n",
            "# Real Heading\n",
            "Real body.\n",
            "> ```md\n",
            "> ## Fake Fenced Quote Heading\n",
            "> # Callout <!-- unclosed\n",
            "## Heading <!--> text\n",
            "Abrupt body.\n",
            "## Lone <!-->\n",
            "Lone body.\n",
            "## Arrow <!---> tail\n",
            "Arrow body.\n",
        ),
    )
    .unwrap();

    // Act
    let real =
        MarkdownExtractor::extract(&md, "p41.md", Some("real-heading"), SliceKind::Body).unwrap();
    let abrupt =
        MarkdownExtractor::extract(&md, "p41.md", Some("heading--text"), SliceKind::Body).unwrap();
    let lone = MarkdownExtractor::extract(&md, "p41.md", Some("lone"), SliceKind::Body).unwrap();
    let arrow =
        MarkdownExtractor::extract(&md, "p41.md", Some("arrow--tail"), SliceKind::Body).unwrap();
    let fake = MarkdownExtractor::extract(
        &md,
        "p41.md",
        Some("fake-fenced-quote-heading"),
        SliceKind::Body,
    );

    // Assert
    assert!(real.canonical.contains("Real body."));
    assert!(real.canonical.contains("> # Callout <!-- unclosed"));
    assert_eq!(abrupt.canonical, "## Heading <!--> text\nAbrupt body.");
    assert_eq!(lone.canonical, "## Lone <!-->\nLone body.");
    assert_eq!(arrow.canonical, "## Arrow <!---> tail\nArrow body.");
    assert!(matches!(
        fake,
        Err(ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ..
        })
    ));
}
