use std::fs;
use std::path::Path;

use tempfile::TempDir;

use super::*;
use crate::extractors::tests::read_utf8_normalized;
use crate::extractors::{check_regular_file_exists, format_target_label};
use crate::models::IssueKind;

pub(super) struct MarkdownExtractor;

impl MarkdownExtractor {
    pub(super) fn extract(
        file_path: &Path,
        rel_path: &str,
        selector: Option<&str>,
        slice_kind: SliceKind,
    ) -> Result<EvidenceResult, ClaimLockError> {
        let target_label = format_target_label(rel_path, selector);
        validate_markdown_slice(slice_kind, &target_label)?;
        let content = read_utf8_normalized(file_path, &target_label)?;
        let lines: Vec<&str> = content.split('\n').collect();
        let headings = collect_markdown_headings(&lines);
        extract_from_markdown(&content, &headings, selector, slice_kind, &target_label)
    }
}

struct TextFallbackExtractor;

impl TextFallbackExtractor {
    fn extract(
        file_path: &Path,
        rel_path: &str,
        selector: Option<&str>,
        slice_kind: SliceKind,
    ) -> Result<EvidenceResult, ClaimLockError> {
        let target_label = format_target_label(rel_path, selector);
        validate_text_fallback_request(rel_path, selector, slice_kind, &target_label)?;
        if slice_kind == SliceKind::Exists {
            return check_regular_file_exists(file_path, &target_label);
        }
        let content = read_utf8_normalized(file_path, &target_label)?;
        Ok(extract_from_text(&content))
    }
}

#[test]
fn test_text_fallback_normalizes_whitespace_and_rejects_selectors_or_code_slices() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let f1 = dir.path().join("Dockerfile");
    let f2 = dir.path().join("Dockerfile2");
    fs::write(&f1, "FROM alpine   \n\n\nRUN echo hi  \n").unwrap();
    fs::write(&f2, "FROM alpine\r\n\r\nRUN echo hi\r\n").unwrap();

    // Act
    let r1 = TextFallbackExtractor::extract(&f1, "Dockerfile", None, SliceKind::Body).unwrap();
    let r2 = TextFallbackExtractor::extract(&f2, "Dockerfile2", None, SliceKind::Body).unwrap();
    let sel_err =
        TextFallbackExtractor::extract(&f1, "Dockerfile", Some("EXPOSE"), SliceKind::Body)
            .unwrap_err();
    let slice_err =
        TextFallbackExtractor::extract(&f1, "Dockerfile", None, SliceKind::Deps).unwrap_err();

    // Assert
    assert_eq!(r1.sig, r2.sig);
    assert!(matches!(
        sel_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ..
        }
    ));
    assert!(matches!(
        slice_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::UnsupportedSlice,
            ..
        }
    ));
}

#[test]
fn test_markdown_frontmatter_link_slugs_empty_headings_and_binary_exists() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let md = dir.path().join("guide.md");
    let bin = dir.path().join("logo.png");
    fs::write(
        &md,
        concat!(
            "---\n",
            "title: Guide\n",
            "# Frontmatter Comment\n",
            "---\n\n",
            "## \n",
            "## See [Message Queue](docs/mq.md)\n",
            "Queue notes.\n",
            "<!--\n",
            "## Commented Heading\n",
            "-->\n",
        ),
    )
    .unwrap();
    fs::write(&bin, [0x89, b'P', b'N', b'G', 0x00, 0xFF]).unwrap();

    // Act
    let mq =
        MarkdownExtractor::extract(&md, "guide.md", Some("see-message-queue"), SliceKind::Body)
            .unwrap();
    let fm_heading = MarkdownExtractor::extract(
        &md,
        "guide.md",
        Some("frontmatter-comment"),
        SliceKind::Body,
    );
    let commented =
        MarkdownExtractor::extract(&md, "guide.md", Some("commented-heading"), SliceKind::Body);
    let bin_exists =
        TextFallbackExtractor::extract(&bin, "logo.png", None, SliceKind::Exists).unwrap();
    let bin_body = TextFallbackExtractor::extract(&bin, "logo.png", None, SliceKind::Body);

    // Assert
    assert!(mq.canonical.contains("Queue notes."));
    assert!(matches!(
        fm_heading,
        Err(ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ..
        })
    ));
    assert!(matches!(
        commented,
        Err(ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ..
        })
    ));
    assert_eq!(bin_exists.canonical, "exists");
    assert!(matches!(
        bin_body,
        Err(ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ..
        })
    ));
}

#[test]
fn test_markdown_link_stripping_linear_nested_stale_list_fence_and_empty_heading_boundary() {
    // Arrange: adversarial 20k unclosed `[` and deeply nested `[[[...]]]` + nested links
    let unclosed = "[".repeat(20_000);
    let deep_links = format!("{}ok{}", "[".repeat(10_000), "](u)".repeat(10_000));
    assert_eq!(github_slug(&unclosed), "");
    assert_eq!(github_slug(&deep_links), "ok");
    assert_eq!(github_slug("See [API [v2](u1)](u2)"), "see-api-v2");

    // Top-level fence after list item must NOT close on 4-space indented ```
    let dir = TempDir::new().unwrap();
    let fence_md = dir.path().join("fence.md");
    fs::write(
        &fence_md,
        concat!(
            "- List item\n\n",
            "```md\n",
            "    ```\n",
            "## Fake Heading Still Inside Fence\n",
            "```\n",
            "## Real Heading\n",
            "Real body.\n",
        ),
    )
    .unwrap();

    // Empty-slug heading (# 🚀) must terminate `# Intro` and reset hierarchy for `## Details`
    let boundary_md = dir.path().join("boundary.md");
    fs::write(
        &boundary_md,
        concat!(
            "# Intro\n",
            "Intro body.\n",
            "# 🚀\n",
            "Emoji body.\n",
            "## Details\n",
            "Details body.\n",
        ),
    )
    .unwrap();

    // Act
    let fake = MarkdownExtractor::extract(
        &fence_md,
        "fence.md",
        Some("fake-heading-still-inside-fence"),
        SliceKind::Body,
    );
    let real =
        MarkdownExtractor::extract(&fence_md, "fence.md", Some("real-heading"), SliceKind::Body)
            .unwrap();
    let intro =
        MarkdownExtractor::extract(&boundary_md, "boundary.md", Some("intro"), SliceKind::Body)
            .unwrap();
    let wrong_parent = MarkdownExtractor::extract(
        &boundary_md,
        "boundary.md",
        Some("intro/details"),
        SliceKind::Body,
    );
    let details = MarkdownExtractor::extract(
        &boundary_md,
        "boundary.md",
        Some("details"),
        SliceKind::Body,
    )
    .unwrap();

    // Assert
    assert!(matches!(
        fake,
        Err(ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ..
        })
    ));
    assert!(real.canonical.contains("Real body."));
    assert!(intro.canonical.contains("Intro body."));
    assert!(!intro.canonical.contains("Emoji body."));
    assert!(!intro.canonical.contains("Details body."));
    assert!(matches!(
        wrong_parent,
        Err(ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ..
        })
    ));
    assert!(details.canonical.contains("Details body."));
}

#[test]
fn test_markdown_commonmark_atx_headings_and_selector_parsing() {
    // Arrange
    assert_eq!(parse_atx_heading("#\tTab Title"), Some((1, "Tab Title")));
    assert_eq!(parse_atx_heading("#"), Some((1, "")));
    assert_eq!(parse_atx_heading("##"), Some((2, "")));
    assert_eq!(
        parse_atx_heading("   ### Three Spaces"),
        Some((3, "Three Spaces"))
    );
    assert_eq!(parse_atx_heading("    # Four Spaces"), None);
    assert_eq!(parse_atx_heading("\t# Tab Indented"), None);
    assert_eq!(parse_atx_heading("####### Seven"), None);
    assert_eq!(parse_atx_heading("#hashtag"), None);

    assert_eq!(
        parse_markdown_selector("Backend / Configuration"),
        Some(vec!["backend".to_owned(), "configuration".to_owned()])
    );
    assert_eq!(
        parse_markdown_selector("Message Queue (SQS)"),
        Some(vec!["message-queue-sqs".to_owned()])
    );
    assert_eq!(parse_markdown_selector(""), None);
    assert_eq!(parse_markdown_selector("backend//config"), None);
    assert_eq!(parse_markdown_selector("🚀"), None);

    let dir = TempDir::new().unwrap();
    let md = dir.path().join("commonmark.md");
    fs::write(
        &md,
        concat!(
            "#\tTab Title\n",
            "Tab body line.\n",
            "    # not-heading\n",
            "#\n",
            "After bare heading.\n",
            "## Final Section\n",
            "Final body.\n",
        ),
    )
    .unwrap();

    // Act
    let tab_sec =
        MarkdownExtractor::extract(&md, "commonmark.md", Some("tab-title"), SliceKind::Body)
            .unwrap();
    let not_heading =
        MarkdownExtractor::extract(&md, "commonmark.md", Some("not-heading"), SliceKind::Body);
    let final_sec =
        MarkdownExtractor::extract(&md, "commonmark.md", Some("final-section"), SliceKind::Body)
            .unwrap();

    // Assert
    assert_eq!(
        tab_sec.canonical,
        "#\tTab Title\nTab body line.\n    # not-heading"
    );
    assert!(matches!(
        not_heading,
        Err(ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ..
        })
    ));
    assert_eq!(final_sec.canonical, "## Final Section\nFinal body.");
}

#[test]
fn test_markdown_adversarial_backtick_runs_and_html_comment_scanning() {
    // Arrange: 250 distinct unmatched backtick run lengths (3..=252), matched length-2 span, and real HTML comment
    let mut adversarial = String::new();
    for len in 3..=252 {
        for _ in 0..len {
            adversarial.push('`');
        }
        adversarial.push_str(" a < b ");
    }
    adversarial.push_str("`` <!-- suppressed --> `` <!-- real comment -->");

    let mut in_comment = false;
    let mut comments = Vec::new();
    let mut outside = String::new();

    // Act
    let saw = scan_html_comments_on_line(
        &adversarial,
        true,
        &mut in_comment,
        |chunk| outside.push_str(chunk),
        |seg| comments.push(seg.to_owned()),
    );

    // Fast-path line without `<!--`
    let mut fast_in_comment = false;
    let mut fast_outside = String::new();
    let mut fast_comments = Vec::new();
    let fast_saw = scan_html_comments_on_line(
        "Plain line with `inline code` and no comments.",
        true,
        &mut fast_in_comment,
        |chunk| fast_outside.push_str(chunk),
        |seg| fast_comments.push(seg.to_owned()),
    );

    // Type 2 multiline comment opened after adversarial unmatched backtick runs hides heading
    let mut doc = String::new();
    for len in 1..=250 {
        for _ in 0..len {
            doc.push('`');
        }
        doc.push(' ');
    }
    doc.push_str("\n<!--\n## Hidden Heading\n-->\n## Visible Heading\nVisible body.\n");
    let lines: Vec<&str> = doc.split('\n').collect();
    let headings = collect_markdown_headings(&lines);
    let hidden = extract_from_markdown(
        &doc,
        &headings,
        Some("hidden-heading"),
        SliceKind::Body,
        "t",
    );
    let visible = extract_from_markdown(
        &doc,
        &headings,
        Some("visible-heading"),
        SliceKind::Body,
        "t",
    )
    .unwrap();

    // Assert
    assert!(saw);
    assert!(!in_comment);
    assert_eq!(comments, vec![" real comment "]);
    assert!(outside.contains("`` <!-- suppressed --> ``"));

    assert!(!fast_saw);
    assert!(!fast_in_comment);
    assert_eq!(
        fast_outside,
        "Plain line with `inline code` and no comments."
    );
    assert_eq!(fast_comments, Vec::<String>::new());

    assert!(matches!(
        hidden,
        Err(ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ..
        })
    ));
    assert_eq!(visible.canonical, "## Visible Heading\nVisible body.");
}

#[test]
fn test_markdown_html_comment_scanner_handles_backslash_escaped_backticks() {
    // Arrange & Act helper
    let scan_line = |line: &str| {
        let mut in_comment = false;
        let mut outside = String::new();
        let mut comments = Vec::new();
        let saw = scan_html_comments_on_line(
            line,
            true,
            &mut in_comment,
            |chunk| outside.push_str(chunk),
            |seg| comments.push(seg.to_owned()),
        );
        (saw, in_comment, outside, comments)
    };

    // Act: (1) escaped single backtick, (2) double backslash (unescaped), (3) escaped first of double backtick,
    // (4) literal backslash inside active code span, (5) triple backslash (odd -> escaped)
    let escaped_single = scan_line(r"Use \` literal <!-- real1 --> and `code`");
    let double_bs = scan_line(r"Use \\`<!-- suppressed1 -->` after");
    let escaped_first_of_double = scan_line(r"Use \``<!-- suppressed2 -->` after");
    let literal_bs_in_code = scan_line(r"Code `foo \` <!-- real2 -->");
    let triple_bs = scan_line(r"Use \\\` literal <!-- real3 --> and `code`");

    // Type 2 multiline comment opened after escaped backtick must still hide headings
    let doc = "Use \\` tick\n<!--\n## Hidden After Escape\n-->\n## Visible After Escape\nBody.\n";
    let lines: Vec<&str> = doc.split('\n').collect();
    let headings = collect_markdown_headings(&lines);
    let hidden = extract_from_markdown(
        doc,
        &headings,
        Some("hidden-after-escape"),
        SliceKind::Body,
        "t",
    );
    let visible = extract_from_markdown(
        doc,
        &headings,
        Some("visible-after-escape"),
        SliceKind::Body,
        "t",
    )
    .unwrap();

    // Assert
    assert!(escaped_single.0);
    assert!(!escaped_single.1);
    assert_eq!(escaped_single.2, r"Use \` literal  and `code`");
    assert_eq!(escaped_single.3, vec![" real1 "]);

    assert!(!double_bs.0);
    assert!(!double_bs.1);
    assert_eq!(double_bs.2, r"Use \\`<!-- suppressed1 -->` after");
    assert_eq!(double_bs.3, Vec::<String>::new());

    assert!(!escaped_first_of_double.0);
    assert!(!escaped_first_of_double.1);
    assert_eq!(
        escaped_first_of_double.2,
        r"Use \``<!-- suppressed2 -->` after"
    );
    assert_eq!(escaped_first_of_double.3, Vec::<String>::new());

    assert!(literal_bs_in_code.0);
    assert!(!literal_bs_in_code.1);
    assert_eq!(literal_bs_in_code.2, r"Code `foo \` ");
    assert_eq!(literal_bs_in_code.3, vec![" real2 "]);

    assert!(triple_bs.0);
    assert!(!triple_bs.1);
    assert_eq!(triple_bs.3, vec![" real3 "]);

    assert!(matches!(
        hidden,
        Err(ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ..
        })
    ));
    assert_eq!(visible.canonical, "## Visible After Escape\nBody.");
}

#[test]
fn test_markdown_handles_leading_utf8_bom_for_headings_and_frontmatter() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let plain_h = dir.path().join("plain_h.md");
    let bom_h = dir.path().join("bom_h.md");
    let bom_fm = dir.path().join("bom_fm.md");
    fs::write(&plain_h, "# Title\nhello\n").unwrap();
    fs::write(&bom_h, "\u{FEFF}# Title\nhello\n").unwrap();
    fs::write(
        &bom_fm,
        "\u{FEFF}---\ntitle: test\n# FakeHeading\n---\n# Real\nbody\n",
    )
    .unwrap();

    // Act
    let plain_sec =
        MarkdownExtractor::extract(&plain_h, "plain_h.md", Some("Title"), SliceKind::Body).unwrap();
    let bom_sec =
        MarkdownExtractor::extract(&bom_h, "bom_h.md", Some("Title"), SliceKind::Body).unwrap();
    let fake_sec =
        MarkdownExtractor::extract(&bom_fm, "bom_fm.md", Some("FakeHeading"), SliceKind::Body);
    let real_sec =
        MarkdownExtractor::extract(&bom_fm, "bom_fm.md", Some("Real"), SliceKind::Body).unwrap();

    // Assert
    assert_eq!(bom_sec.sig, plain_sec.sig);
    assert_eq!(bom_sec.canonical, "# Title\nhello");
    assert!(matches!(
        fake_sec,
        Err(ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ..
        })
    ));
    assert_eq!(real_sec.canonical, "# Real\nbody");
}

#[test]
fn test_markdown_list_item_fences_and_inline_html_comment_heading_slugs() {
    // Arrange (Pass 37 #3, #16)
    let dir = TempDir::new().unwrap();
    let list_md = dir.path().join("guide.md");
    fs::write(
        &list_md,
        concat!(
            "- ```markdown\n",
            "  # Fake Backtick\n",
            "  <!-- claimlock: hidden_a.txt (exists) -->\n",
            "  ```\n",
            "\n",
            "## Real Heading\n",
            "Real body.\n",
            "<!-- claimlock: real_a.txt (exists) -->\n",
            "\n",
            "1. ~~~sh\n",
            "   # Fake Tilde\n",
            "   <!-- claimlock: hidden_b.txt (exists) -->\n",
            "   ~~~\n",
            "\n",
            "## Second Heading <!-- claimlock: real_b.txt (exists) -->\n",
            "Second body.\n",
        ),
    )
    .unwrap();

    // Act
    let scan =
        crate::scanner::scan_repo_with_limit(dir.path(), &["guide.md".to_owned()], 1024 * 1024)
            .unwrap();
    let fake_bt =
        MarkdownExtractor::extract(&list_md, "guide.md", Some("fake-backtick"), SliceKind::Body);
    let fake_ti =
        MarkdownExtractor::extract(&list_md, "guide.md", Some("fake-tilde"), SliceKind::Body);
    let real_h =
        MarkdownExtractor::extract(&list_md, "guide.md", Some("real-heading"), SliceKind::Body)
            .unwrap();
    let second_h = MarkdownExtractor::extract(
        &list_md,
        "guide.md",
        Some("second-heading"),
        SliceKind::Body,
    )
    .unwrap();

    // Assert (#3): fenced list items mask inner headings/directives without inverting post-fence content
    assert_eq!(scan.errors, Vec::new());
    let targets: Vec<String> = scan
        .directives
        .iter()
        .map(crate::models::Directive::target)
        .collect();
    assert_eq!(targets, vec!["real_a.txt", "real_b.txt"]);
    assert!(matches!(
        fake_bt,
        Err(ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ..
        })
    ));
    assert!(matches!(
        fake_ti,
        Err(ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ..
        })
    ));
    assert!(real_h.canonical.contains("Real body."));

    // Assert (#16): inline HTML comment inside ATX heading does not corrupt slug
    assert_eq!(
        github_slug("Architecture <!-- claimlock: a.txt (exists) -->"),
        "architecture"
    );
    assert!(second_h.canonical.contains("Second body."));
}

#[test]
fn test_markdown_pass38_list_fence_min_indent_overindented_marker_and_tab_stops() {
    // Arrange (Pass 38 #12, #13, #17, #18)
    let dir = TempDir::new().unwrap();

    // #12a: col-0 ``` terminates list fence and opens top-level fence
    let top_fence_md = dir.path().join("f12a.md");
    fs::write(
        &top_fence_md,
        "- ```\n```\n# HeadingInsideTopFence\n<!-- claimlock: missing.txt (exists) -->\n```\n",
    )
    .unwrap();
    let scan12a =
        crate::scanner::scan_repo_with_limit(dir.path(), &["f12a.md".to_owned()], 1024 * 1024)
            .unwrap();
    assert_eq!(scan12a.directives.len(), 0);
    assert!(
        MarkdownExtractor::extract(
            &top_fence_md,
            "f12a.md",
            Some("headinginsidetopfence"),
            SliceKind::Body
        )
        .is_err()
    );

    // #12b: col-0 heading terminates unclosed list fence
    let after_list_md = dir.path().join("f12b.md");
    fs::write(
        &after_list_md,
        "- ```\n  code\n# RealHeadingAfterList\nBody\n",
    )
    .unwrap();
    let h12b = MarkdownExtractor::extract(
        &after_list_md,
        "f12b.md",
        Some("realheadingafterlist"),
        SliceKind::Body,
    )
    .unwrap();
    assert!(h12b.canonical.contains("Body"));

    // #13: >= 4 spaces after paragraph is lazy continuation, not a list-item fence
    let f13 = dir.path().join("f13.md");
    fs::write(
        &f13,
        "Intro paragraph\n    - ```rust\n# RealHeadingAfter4SpaceDash\nBody\n",
    )
    .unwrap();
    let h13 = MarkdownExtractor::extract(
        &f13,
        "f13.md",
        Some("realheadingafter4spacedash"),
        SliceKind::Body,
    )
    .unwrap();
    assert!(h13.canonical.contains("Body"));

    // #17: tab-delimited list markers mask nested fences
    let f17 = dir.path().join("f17.md");
    fs::write(
        &f17,
        "-\t```md\n\t<!-- claimlock: missing1.txt (exists) -->\n\t```\n\n1.\t```md\n\t<!-- claimlock: missing2.txt (exists) -->\n\t```\n",
    )
    .unwrap();
    let scan17 =
        crate::scanner::scan_repo_with_limit(dir.path(), &["f17.md".to_owned()], 1024 * 1024)
            .unwrap();
    assert_eq!(scan17.directives.len(), 0);

    // #18: `"  \t"` expands to 4 columns (< 6 inside `- item`), so directive is live
    let f18 = dir.path().join("f18.md");
    fs::write(&f18, "- item\n\n  \t<!-- claimlock: a.txt (exists) -->\n").unwrap();
    let scan18 =
        crate::scanner::scan_repo_with_limit(dir.path(), &["f18.md".to_owned()], 1024 * 1024)
            .unwrap();
    assert_eq!(scan18.directives.len(), 1);
    assert_eq!(scan18.directives[0].target(), "a.txt");
}

#[test]
fn test_markdown_pass39_backslash_escaped_html_comments() {
    // Arrange (#34): escaped `\<!--` and `\\\<!--` stay outside, while `\\<!--` opens comment
    // both with and without backticks on the line; HTML mode (`respect_inline_code = false`) ignores `\`.
    let dir = TempDir::new().unwrap();
    let md = dir.path().join("esc_comment.md");
    fs::write(
        &md,
        concat!(
            "Escaped \\<!-- claimlock: fake1.txt (exists) -->\n",
            "Odd triple \\\\\\<!-- claimlock: fake2.txt (exists) -->\n",
            "Even double \\\\<!-- claimlock: real1.txt (exists) -->\n",
            "With code `x` and \\<!-- claimlock: fake3.txt (exists) -->\n",
            "With code `x` and \\\\<!-- claimlock: real2.txt (exists) -->\n",
            "\\<!--\n",
            "## Visible Heading After Escaped Open\n",
            "Visible body.\n",
            "-->\n",
        ),
    )
    .unwrap();
    let html = dir.path().join("raw.html");
    fs::write(&html, "\\<!-- claimlock: html_real.txt (exists) -->\n").unwrap();

    // Act
    let scan_md = crate::scanner::scan_repo_with_limit(
        dir.path(),
        &["esc_comment.md".to_owned()],
        1024 * 1024,
    )
    .unwrap();
    let scan_html =
        crate::scanner::scan_repo_with_limit(dir.path(), &["raw.html".to_owned()], 1024 * 1024)
            .unwrap();
    let visible = MarkdownExtractor::extract(
        &md,
        "esc_comment.md",
        Some("visible-heading-after-escaped-open"),
        SliceKind::Body,
    )
    .unwrap();

    // Assert
    let md_targets: Vec<String> = scan_md
        .directives
        .iter()
        .map(crate::models::Directive::target)
        .collect();
    assert_eq!(md_targets, vec!["real1.txt", "real2.txt"]);
    let html_targets: Vec<String> = scan_html
        .directives
        .iter()
        .map(crate::models::Directive::target)
        .collect();
    assert_eq!(html_targets, vec!["html_real.txt"]);
    assert!(visible.canonical.contains("Visible body."));
    assert_eq!(
        github_slug("Title \\<!-- literal -->"),
        "title----literal---"
    );
    assert_eq!(github_slug("Title\\\\<!-- hidden -->"), "title");
}

#[test]
fn test_markdown_pass41_abrupt_close_html_comments_and_slugs() {
    // Arrange & Assert (Pass 41 #8): CommonMark §6.6 / HTML5 abrupt-close empty comments
    // `<!-->` and `<!--->` self-close immediately without swallowing subsequent content.
    assert_eq!(github_slug("Heading <!--> text"), "heading--text");
    assert_eq!(github_slug("Lone <!-->"), "lone");
    assert_eq!(github_slug("Heading <!---> text"), "heading--text");
    assert_eq!(github_slug("Lone <!--->"), "lone");
    assert_eq!(
        github_slug("Title <!--> <!-- claimlock: a.rs (exists) -->"),
        "title"
    );
    assert_eq!(github_slug("Title <!---> <!-- hidden -->"), "title");
    assert_eq!(
        github_slug("Heading <!--> <!-- unclosed"),
        "heading-----unclosed"
    );

    let scan_line = |line: &str, respect_inline_code: bool, allow_unclosed: bool| {
        let mut in_comment = false;
        let mut outside = String::new();
        let mut comments = Vec::new();
        let saw = if allow_unclosed {
            scan_html_comments_on_line(
                line,
                respect_inline_code,
                &mut in_comment,
                |chunk| outside.push_str(chunk),
                |seg| comments.push(seg.to_owned()),
            )
        } else {
            scan_inline_html_comments_on_line(
                line,
                respect_inline_code,
                |chunk| outside.push_str(chunk),
                |seg| comments.push(seg.to_owned()),
            )
        };
        (saw, in_comment, outside, comments)
    };

    // Prose & ATX inline modes with and without backticks
    for (line, expected_out, expected_comments) in [
        ("Text <!--> after", "Text  after", vec![""]),
        ("Text <!---> after", "Text  after", vec![""]),
        (
            "Text <!--><!-- claimlock: a.rs (exists) -->",
            "Text ",
            vec!["", " claimlock: a.rs (exists) "],
        ),
        (
            "`<!-->` <!--> <!-- claimlock: a.rs (exists) -->",
            "`<!-->`  ",
            vec!["", " claimlock: a.rs (exists) "],
        ),
        (
            "\\<!--> <!-- claimlock: a.rs (exists) -->",
            "\\<!--> ",
            vec![" claimlock: a.rs (exists) "],
        ),
    ] {
        for allow_unclosed in [true, false] {
            let (saw, in_comment, out, comments) = scan_line(line, true, allow_unclosed);
            assert!(saw, "expected comment on {line:?}");
            assert!(!in_comment, "abrupt close leaked state on {line:?}");
            assert_eq!(out, expected_out, "outside mismatch on {line:?}");
            assert_eq!(comments, expected_comments, "comments mismatch on {line:?}");
        }
    }

    // Normal unclosed `<!--` still stays open across lines in block mode and literal in inline mode
    let (_, block_open, _, _) = scan_line("Text <!-- unclosed", true, true);
    assert!(block_open);
    let (inline_saw, inline_open, inline_out, _) = scan_line("Heading <!-- unclosed", true, false);
    assert!(!inline_saw);
    assert!(!inline_open);
    assert_eq!(inline_out, "Heading <!-- unclosed");

    // HTML mode ignores Markdown backslashes before `<!-->`
    let (html_saw, html_open, html_out, html_comments) =
        scan_line("\\<!--> <!-- ok -->", false, true);
    assert!(html_saw);
    assert!(!html_open);
    assert_eq!(html_out, "\\ ");
    assert_eq!(html_comments, vec!["", " ok "]);
}
