use std::fmt::Write as _;
use std::fs;

use tempfile::TempDir;

use crate::models::SliceKind;
use crate::scanner::tests::scan_file;

#[test]
fn test_markdown_claim_extraction_and_code_block_exclusions() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let doc = dir.path().join("docs/features.md");
    fs::create_dir_all(doc.parent().unwrap()).unwrap();
    fs::write(
        &doc,
        concat!(
            "<!-- claimlock: src/boot.py#init (exists) -->\n",
            "Service initializes the worker pool on startup.\n\n",
            "Inline claim uses SQS. <!-- claimlock: src/handler.py#process (deps) -->\n\n",
            "- Orders are published to v1 topic.\n",
            "<!-- claimlock: infra/config.yaml#queue.topic -->\n",
            "<!-- claimlock: src/events.py#ORDERS_TOPIC (value) -->\n\n",
            "Inline backticks ignored: `<!-- claimlock: fake/a.py (exists) -->`\n\n",
            "```markdown\n",
            "<!-- claimlock: fake/fence3.py (exists) -->\n",
            "```\n\n",
            "````markdown\n",
            "```html\n",
            "<!-- claimlock: fake/fence4.py (exists) -->\n",
            "```\n",
            "````\n\n",
            "~~~md\n",
            "<!-- claimlock: fake/tilde.py (exists) -->\n",
            "~~~\n\n",
            "    <!-- claimlock: fake/indented.py (exists) -->\n",
        ),
    )
    .unwrap();

    // Act
    let res = scan_file(dir.path(), "docs/features.md").unwrap();

    // Assert
    assert!(res.errors.is_empty(), "unexpected errors: {:?}", res.errors);
    assert_eq!(res.directives.len(), 4);

    assert_eq!(res.directives[0].target(), "src/boot.py#init");
    assert_eq!(res.directives[0].slice, SliceKind::Exists);
    assert_eq!(
        res.directives[0].claim_text,
        "Service initializes the worker pool on startup."
    );

    assert_eq!(res.directives[1].target(), "src/handler.py#process");
    assert_eq!(res.directives[1].slice, SliceKind::Deps);
    assert_eq!(res.directives[1].claim_text, "Inline claim uses SQS.");

    assert_eq!(res.directives[2].target(), "infra/config.yaml#queue.topic");
    assert_eq!(res.directives[2].slice, SliceKind::Value);
    assert_eq!(
        res.directives[2].claim_text,
        "- Orders are published to v1 topic."
    );

    assert_eq!(res.directives[3].target(), "src/events.py#ORDERS_TOPIC");
    assert_eq!(res.directives[3].slice, SliceKind::Value);
    assert_eq!(
        res.directives[3].claim_text,
        "- Orders are published to v1 topic."
    );
}

#[test]
fn test_markdown_multiline_html_comment_lone_backtick_and_quoted_bracket_selector() {
    // Arrange
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("guide.md"),
        concat!(
            "Multi-line directive claim.\n",
            "<!--\n",
            "claimlock: src/app.py#TOPIC (value)\n",
            "-->\n\n",
            "Use a single ` backtick in prose <!-- claimlock: src/app.py (exists) -->\n\n",
            "Spaced JSON key. <!-- claimlock: config.json#[\"my key\"] (value) -->\n",
        ),
    )
    .unwrap();

    // Act
    let res = scan_file(dir.path(), "guide.md").unwrap();

    // Assert
    assert_eq!(res.errors, Vec::new());
    assert_eq!(res.directives.len(), 3);
    assert_eq!(res.directives[0].claim_text, "Multi-line directive claim.");
    assert_eq!(res.directives[1].target(), "src/app.py");
    assert_eq!(res.directives[2].target(), "config.json#[\"my key\"]");
    assert_eq!(res.directives[2].slice, SliceKind::Value);
}

#[test]
fn test_markdown_frontmatter_loose_lists_html_comment_desync_and_html_files() {
    // Arrange
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("doc.md"),
        concat!(
            "---\n",
            "title: Demo\n",
            "<!-- claimlock: fake/frontmatter.py (exists) -->\n",
            "---\n\n",
            "- Loose list item.\n\n",
            "    List continuation claim.\n",
            "    <!-- claimlock: src/list.py#item (signature) -->\n\n",
            "<!--\n",
            "```\n",
            "note inside comment\n\n",
            "    -->\n\n",
            "After comment claim. <!-- claimlock: src/after.py (exists) -->\n",
        ),
    )
    .unwrap();
    fs::write(
        dir.path().join("index.html"),
        "<p>Hero</p> <!-- claimlock: src/hero.ts#Hero (signature) -->\n",
    )
    .unwrap();

    // Act
    let md = scan_file(dir.path(), "doc.md").unwrap();
    let html = scan_file(dir.path(), "index.html").unwrap();

    // Assert
    assert_eq!(md.errors, Vec::new());
    assert_eq!(md.directives.len(), 2);
    assert_eq!(md.directives[0].target(), "src/list.py#item");
    assert_eq!(md.directives[0].claim_text, "List continuation claim.");
    assert_eq!(md.directives[1].target(), "src/after.py");
    assert_eq!(md.directives[1].claim_text, "After comment claim.");

    assert_eq!(html.errors, Vec::new());
    assert_eq!(html.directives.len(), 1);
    assert_eq!(html.directives[0].target(), "src/hero.ts#Hero");
    assert_eq!(html.directives[0].claim_text, "<p>Hero</p>");
}

#[test]
fn test_markdown_scanner_adversarial_backtick_runs_linear_and_accurate() {
    // Arrange: 250 distinct unmatched backtick runs (3..=252) + matched length-2 code span + real directive
    let dir = TempDir::new().unwrap();
    let mut line = String::new();
    for len in 3..=252 {
        for _ in 0..len {
            line.push('`');
        }
        line.push(' ');
    }
    line.push_str(
        "`` <!-- claimlock: fake/in_code.py (exists) --> `` <!-- claimlock: src/real.py#run (signature) -->\n",
    );
    fs::write(dir.path().join("dos.md"), &line).unwrap();

    // Act
    let res = scan_file(dir.path(), "dos.md").unwrap();

    // Assert
    assert_eq!(res.errors, Vec::new());
    assert_eq!(res.directives.len(), 1);
    assert_eq!(res.directives[0].target(), "src/real.py#run");
    assert_eq!(res.directives[0].slice, SliceKind::Signature);
    assert!(res.directives[0].claim_text.starts_with("``` ```` `````"));
}

#[test]
fn test_markdown_scanner_commonmark_atx_heading_boundaries() {
    // Arrange
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("headings.md"),
        concat!(
            "Intro before tab heading.\n",
            "#\tTab Heading\n",
            "<!-- claimlock: src/a.py (exists) -->\n\n",
            "#\tTab Heading Two\n",
            "Body under tab heading.\n",
            "<!-- claimlock: src/b.py (exists) -->\n\n",
            "Paragraph start.\n",
            "    # not-a-heading\n",
            "<!-- claimlock: src/c.py (exists) -->\n\n",
            "Intro before bare heading.\n",
            "#\n",
            "<!-- claimlock: src/d.py (exists) -->\n\n",
            "Intro before bare heading two.\n",
            "#\n",
            "Body after bare heading.\n",
            "<!-- claimlock: src/e.py (exists) -->\n",
        ),
    )
    .unwrap();

    // Act
    let res = scan_file(dir.path(), "headings.md").unwrap();

    // Assert
    assert_eq!(res.errors, Vec::new());
    assert_eq!(res.directives.len(), 5);
    assert_eq!(res.directives[0].claim_text, "#\tTab Heading");
    assert_eq!(res.directives[1].claim_text, "Body under tab heading.");
    assert_eq!(
        res.directives[2].claim_text,
        "Paragraph start.\n# not-a-heading"
    );
    assert_eq!(res.directives[3].claim_text, "#");
    assert_eq!(res.directives[4].claim_text, "Body after bare heading.");
}

#[test]
fn test_markdown_scanner_contiguous_multi_hundred_directive_block_group_start_parity() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let mut doc = String::new();
    doc.push_str("Preceding block claim.\n");
    doc.push_str("<!-- non-directive standalone comment at group start -->\n");
    for i in 0..400 {
        writeln!(doc, "<!-- claimlock: src/prev_{i}.py (exists) -->").unwrap();
    }
    doc.push('\n');
    for i in 0..300 {
        writeln!(doc, "<!-- claimlock: src/next_{i}.py (exists) -->").unwrap();
    }
    doc.push_str("Following block claim.\n\n");
    doc.push_str("Inline claim text. <!-- claimlock: src/inline.py (exists) -->\n\n");
    doc.push_str("Separate prose.\n");
    doc.push_str("<!-- claimlock: src/after_inline.py (exists) -->\n");
    fs::write(dir.path().join("many.md"), &doc).unwrap();

    // Act
    let res = scan_file(dir.path(), "many.md").unwrap();

    // Assert
    assert_eq!(res.errors, Vec::new());
    assert_eq!(res.directives.len(), 702);
    for (idx, d) in res.directives[..400].iter().enumerate() {
        assert_eq!(d.target(), format!("src/prev_{idx}.py"));
        assert_eq!(d.claim_text, "Preceding block claim.");
    }
    for (idx, d) in res.directives[400..700].iter().enumerate() {
        assert_eq!(d.target(), format!("src/next_{idx}.py"));
        assert_eq!(d.claim_text, "Following block claim.");
    }
    assert_eq!(res.directives[700].target(), "src/inline.py");
    assert_eq!(res.directives[700].claim_text, "Inline claim text.");
    assert_eq!(res.directives[701].target(), "src/after_inline.py");
    assert_eq!(res.directives[701].claim_text, "Separate prose.");
}

#[test]
fn test_markdown_scanner_blank_separated_standalone_directives_linear_and_exact() {
    // Arrange: thousands of blank-separated standalone directives plus tens of thousands of blank lines
    let dir = TempDir::new().unwrap();
    let mut doc = String::new();
    for i in 0..2_000 {
        writeln!(doc, "<!-- claimlock: src/shared_{i}.py (exists) -->\n").unwrap();
    }
    doc.push_str("Shared following paragraph.\nSecond paragraph line.\n\n");
    for i in 0..1_000 {
        writeln!(doc, "<!-- claimlock: src/tail_{i}.py (exists) -->\n").unwrap();
    }
    doc.push_str(&"\n".repeat(20_000));
    fs::write(dir.path().join("sparse.md"), &doc).unwrap();

    // Direct 5,000-directive + 100,000-blank-line stress case (would be 5e8 ops if quadratic)
    let mut stress_doc = String::new();
    for i in 0..5_000 {
        writeln!(stress_doc, "<!-- claimlock: src/s_{i}.py (exists) -->\n").unwrap();
    }
    stress_doc.push_str(&"\n".repeat(100_000));

    // Act
    let res = scan_file(dir.path(), "sparse.md").unwrap();
    let raw_stress = super::scan_markdown_or_html(&stress_doc, true);

    // Assert
    assert_eq!(res.errors, Vec::new());
    assert_eq!(res.directives.len(), 3_000);
    for (idx, d) in res.directives[..2_000].iter().enumerate() {
        assert_eq!(d.target(), format!("src/shared_{idx}.py"));
        assert_eq!(
            d.claim_text,
            "Shared following paragraph.\nSecond paragraph line."
        );
    }
    for (idx, d) in res.directives[2_000..].iter().enumerate() {
        assert_eq!(d.target(), format!("src/tail_{idx}.py"));
        assert_eq!(d.claim_text, "");
    }

    assert_eq!(raw_stress.len(), 5_000);
    assert!(raw_stress.iter().all(|d| d.claim_text.is_empty()));
}

#[test]
fn test_markdown_scanner_respects_backslash_escaped_backticks() {
    // Arrange
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("escapes.md"),
        concat!(
            "Escaped single \\` tick <!-- claimlock: src/escaped_single.py (exists) --> and `code`\n",
            "Double backslash \\\\`<!-- claimlock: fake/double_bs.py (exists) -->` stays code.\n",
            "Escaped first of pair \\``<!-- claimlock: fake/escaped_first.py (exists) -->` stays code.\n",
            "Literal backslash inside code `foo \\` <!-- claimlock: src/after_code.py (exists) -->\n",
            "Escaped tick before lone tick \\` <!-- claimlock: src/before_lone.py (exists) --> `\n",
        ),
    )
    .unwrap();

    // Act
    let res = scan_file(dir.path(), "escapes.md").unwrap();

    // Assert
    assert_eq!(res.errors, Vec::new());
    let targets: Vec<String> = res
        .directives
        .iter()
        .map(crate::models::Directive::target)
        .collect();
    assert_eq!(
        targets,
        vec![
            "src/escaped_single.py",
            "src/after_code.py",
            "src/before_lone.py",
        ]
    );
}

#[test]
fn test_markdown_scanner_handles_leading_utf8_bom_frontmatter_and_line1_directive() {
    // Arrange
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("bom_fm.md"),
        concat!(
            "\u{FEFF}---\n",
            "title: test\n",
            "<!-- claimlock: fake.txt (exists) -->\n",
            "---\n",
            "<!-- claimlock: real.txt (exists) -->\n",
            "Real claim.\n",
        ),
    )
    .unwrap();
    fs::write(
        dir.path().join("bom_line1.md"),
        "\u{FEFF}<!-- claimlock: first.txt (exists) -->\nFollowing claim.\n",
    )
    .unwrap();

    // Act
    let fm_res = scan_file(dir.path(), "bom_fm.md").unwrap();
    let line1_res = scan_file(dir.path(), "bom_line1.md").unwrap();

    // Assert
    assert_eq!(fm_res.errors, Vec::new());
    assert_eq!(fm_res.directives.len(), 1);
    assert_eq!(fm_res.directives[0].target(), "real.txt");
    assert_eq!(fm_res.directives[0].claim_text, "Real claim.");

    assert_eq!(line1_res.errors, Vec::new());
    assert_eq!(line1_res.directives.len(), 1);
    assert_eq!(line1_res.directives[0].target(), "first.txt");
    assert_eq!(line1_res.directives[0].claim_text, "Following claim.");
}

#[test]
fn test_markdown_scanner_unclosed_html_comment_on_atx_heading_does_not_swallow_directives() {
    // Arrange (Pass 40 #9)
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("atx_comments.md"),
        concat!(
            "# Heading One <!-- unclosed\n",
            "<!-- claimlock: src/after_top.rs (exists) -->\n\n",
            "## Heading Two <!-- claimlock: src/inline_ok.rs (exists) --> <!-- trailing unclosed\n",
            "<!-- claimlock: src/after_inline.rs (exists) -->\n\n",
            "### Heading Three <!-- claimlock: src/unclosed_fake.rs (exists)\n",
            "<!-- claimlock: src/after_fake.rs (exists) -->\n\n",
            "- # List Heading <!-- unclosed\n",
            "<!-- claimlock: src/after_list.rs (exists) -->\n\n",
            "<!--\n",
            "# Inside Multiline Comment\n",
            "-->\n",
            "<!-- claimlock: src/after_multiline.rs (exists) -->\n",
        ),
    )
    .unwrap();
    fs::write(
        dir.path().join("plain.html"),
        concat!(
            "# Not Markdown Heading <!-- unclosed\n",
            "<!-- claimlock: src/inside_html_comment.rs (exists) -->\n",
            "-->\n",
            "<!-- claimlock: src/after_html_comment.rs (exists) -->\n",
        ),
    )
    .unwrap();

    // Act
    let md_res = scan_file(dir.path(), "atx_comments.md").unwrap();
    let html_res = scan_file(dir.path(), "plain.html").unwrap();

    // Assert
    assert_eq!(md_res.errors, Vec::new());
    let md_targets: Vec<String> = md_res
        .directives
        .iter()
        .map(crate::models::Directive::target)
        .collect();
    assert_eq!(
        md_targets,
        vec![
            "src/after_top.rs",
            "src/inline_ok.rs",
            "src/after_inline.rs",
            "src/after_fake.rs",
            "src/after_list.rs",
            "src/after_multiline.rs",
        ]
    );
    assert_eq!(html_res.errors, Vec::new());
    let html_targets: Vec<String> = html_res
        .directives
        .iter()
        .map(crate::models::Directive::target)
        .collect();
    assert_eq!(html_targets, vec!["src/after_html_comment.rs"]);
}

#[test]
fn test_markdown_pass41_abrupt_close_html_comments_extract_directives() {
    // Arrange (Pass 41 #8): `<!-->` and `<!--->` must never swallow trailing directives
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("abrupt.md"),
        concat!(
            "# Title <!--> <!-- claimlock: src/h1.rs (exists) -->\n",
            "## Title2 <!---> <!-- claimlock: src/h2.rs (exists) -->\n",
            "Prose <!--> <!-- claimlock: src/prose1.rs (exists) -->\n",
            "Prose2 <!---> <!-- claimlock: src/prose2.rs (exists) -->\n\n",
            "<!-->\n",
            "<!-- claimlock: src/after_lone1.rs (exists) -->\n",
            "<!--->\n",
            "<!-- claimlock: src/after_lone2.rs (exists) -->\n",
            "Follow claim.\n\n",
            "`<!-->` <!-- claimlock: src/after_tick.rs (exists) -->\n",
            "\\<!--> <!-- claimlock: src/after_esc.rs (exists) -->\n",
        ),
    )
    .unwrap();
    fs::write(
        dir.path().join("abrupt.html"),
        concat!(
            "<p>Hi</p> <!--> <!-- claimlock: src/html1.rs (exists) -->\n",
            "<p>Bye</p> <!---> <!-- claimlock: src/html2.rs (exists) -->\n",
            "<!-->\n",
            "<!-- claimlock: src/html_lone.rs (exists) -->\n",
        ),
    )
    .unwrap();

    // Act
    let md_res = scan_file(dir.path(), "abrupt.md").unwrap();
    let html_res = scan_file(dir.path(), "abrupt.html").unwrap();

    // Assert
    assert_eq!(md_res.errors, Vec::new());
    let md_targets: Vec<String> = md_res
        .directives
        .iter()
        .map(crate::models::Directive::target)
        .collect();
    assert_eq!(
        md_targets,
        vec![
            "src/h1.rs",
            "src/h2.rs",
            "src/prose1.rs",
            "src/prose2.rs",
            "src/after_lone1.rs",
            "src/after_lone2.rs",
            "src/after_tick.rs",
            "src/after_esc.rs",
        ]
    );
    assert_eq!(md_res.directives[0].claim_text, "# Title");
    assert_eq!(md_res.directives[2].claim_text, "Prose");
    assert_eq!(md_res.directives[5].claim_text, "Follow claim.");

    assert_eq!(html_res.errors, Vec::new());
    let html_targets: Vec<String> = html_res
        .directives
        .iter()
        .map(crate::models::Directive::target)
        .collect();
    assert_eq!(
        html_targets,
        vec!["src/html1.rs", "src/html2.rs", "src/html_lone.rs"]
    );
    assert_eq!(html_res.directives[0].claim_text, "<p>Hi</p>");
}

#[test]
fn test_markdown_pass41_blockquote_fences_comments_and_live_directives() {
    // Arrange (Pass 41 #9): fenced/indented code inside blockquotes is masked, leaving a
    // blockquote resets unclosed fences/comments, and live blockquote directives work cleanly.
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("quotes.md"),
        concat!(
            "> ```md\n",
            "> <!-- claimlock: masked/fence.rs (exists) -->\n",
            "> ```\n",
            "<!-- claimlock: live/after_fence.rs (exists) -->\n\n",
            "> <!-- unclosed comment inside quote\n\n",
            "<!-- claimlock: live/after_unclosed.rs (exists) -->\n\n",
            "> # Callout <!-- unclosed\n\n",
            "<!-- claimlock: live/after_callout.rs (exists) -->\n\n",
            "> <!-- claimlock: live/quote_standalone.rs (exists) -->\n",
            "> Claim text inside quote.\n\n",
            "> <!-- claimlock: live/quote_blank_sep.rs (exists) -->\n",
            ">\n",
            "> Claim after blank quote line.\n\n",
            "> Inline quote claim. <!-- claimlock: live/quote_inline.rs (exists) -->\n\n",
            "> <!--\n",
            "> claimlock: live/quote_multiline.rs (exists)\n",
            "> -->\n",
            "> Multiline claim.\n\n",
            ">     <!-- claimlock: masked/indented.rs (exists) -->\n\n",
            "> > ```md\n",
            "> > <!-- claimlock: masked/nested_unclosed.rs (exists) -->\n",
            "> <!-- claimlock: live/outer_quote.rs (exists) -->\n",
        ),
    )
    .unwrap();

    // Act
    let res = scan_file(dir.path(), "quotes.md").unwrap();

    // Assert
    assert_eq!(res.errors, Vec::new());
    let targets: Vec<String> = res
        .directives
        .iter()
        .map(crate::models::Directive::target)
        .collect();
    assert_eq!(
        targets,
        vec![
            "live/after_fence.rs",
            "live/after_unclosed.rs",
            "live/after_callout.rs",
            "live/quote_standalone.rs",
            "live/quote_blank_sep.rs",
            "live/quote_inline.rs",
            "live/quote_multiline.rs",
            "live/outer_quote.rs",
        ]
    );
    assert_eq!(res.directives[3].claim_text, "> Claim text inside quote.");
    assert_eq!(
        res.directives[4].claim_text,
        "> Claim after blank quote line."
    );
    assert_eq!(res.directives[5].claim_text, "Inline quote claim.");
    assert_eq!(res.directives[6].claim_text, "> Multiline claim.");
}

#[test]
fn test_markdown_pass42_h17_h18_h19_scanner_end_to_end() {
    // Arrange (Pass 42 #17, #18, #19)
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("p42.md"),
        concat!(
            // H17: nested same-line list markers and list-contained blockquotes
            "- - ```md\n",
            "    <!-- claimlock: masked/same_line_list.txt (exists) -->\n",
            "    ```\n",
            "- > ```md\n",
            "  > <!-- claimlock: masked/list_bq.txt (exists) -->\n",
            "  > ```\n",
            "10. item\n\n",
            "    > <!-- unclosed\n\n",
            "<!-- claimlock: live/after_10_bq.txt (exists) -->\n\n",
            // H18.1: Setext underline `-` in paragraph
            "Title\n",
            "-\n",
            "    <!-- claimlock: masked/after_setext_dash.txt (exists) -->\n\n",
            // H18.2: Empty list item + blank line
            "-\n\n",
            "  <!-- claimlock: live/after_empty_item.txt (exists) -->\n\n",
            // H18.3: Non-`1.` ordered list marker cannot interrupt paragraph
            "Paragraph\n",
            "2. ```md\n",
            "<!-- claimlock: live/after_2dot_in_para.txt (exists) -->\n\n",
            // H18.4: List fence dedent closes with prev_blank_or_start = true
            "100. outer\n",
            "     ```md\n",
            "     x\n",
            "    <!-- claimlock: masked/dedent_no_blank.txt (exists) -->\n\n",
            // H18.5: Type 2 HTML comment block closes with prev_blank_or_start = true
            "<!--\n",
            "note\n",
            "-->\n",
            "    <!-- claimlock: masked/after_type2_multi.txt (exists) -->\n\n",
            "<!-- note -->\n",
            "    <!-- claimlock: masked/after_type2_single.txt (exists) -->\n\n",
            // H18.6: Unclosed `<!--` inside list resets on dedent
            "- <!-- unclosed inside list\n",
            "  <!-- claimlock: masked/inside_list_unclosed.txt (exists) -->\n",
            "# Heading\n",
            "<!-- claimlock: live/after_list_unclosed.txt (exists) -->\n\n",
            // H19: Type 1 HTML blocks + multi-line inline code spans + lone backtick
            "<script>\n",
            "const s = \"<!-- claimlock: masked/script.txt (exists) -->\";\n",
            "</script>\n",
            "<PRE><!-- claimlock: masked/pre_single.txt (exists) --></PRE>\n",
            "<style>\n",
            "/* <!-- claimlock: masked/style.txt (exists) --> */\n",
            "</STYLE>\n",
            "<textarea>\n",
            "<!-- claimlock: masked/textarea.txt (exists) -->\n",
            "</textarea>\n\n",
            "Inline `open\n",
            "text <!-- claimlock: masked/multiline_code_span.txt (exists) -->\n",
            "close` <!-- claimlock: live/after_multiline_code_span.txt (exists) -->\n\n",
            "- `list open\n",
            "  text <!-- claimlock: masked/list_multiline_code_span.txt (exists) -->\n",
            "  close`\n\n",
            "Lone ` backtick\n",
            "<!-- claimlock: live/after_lone_backtick.txt (exists) -->\n",
        ),
    )
    .unwrap();

    // Act
    let res = scan_file(dir.path(), "p42.md").unwrap();

    // Assert
    assert_eq!(res.errors, Vec::new());
    let targets: Vec<String> = res
        .directives
        .iter()
        .map(crate::models::Directive::target)
        .collect();
    assert_eq!(
        targets,
        vec![
            "live/after_10_bq.txt",
            "live/after_empty_item.txt",
            "live/after_2dot_in_para.txt",
            "live/after_list_unclosed.txt",
            "live/after_multiline_code_span.txt",
            "live/after_lone_backtick.txt",
        ]
    );
}

#[test]
fn test_markdown_pass43_unclosed_inline_comment_ends_at_blank_and_interruptors() {
    // Arrange (Pass 43 #2)
    let dir = TempDir::new().unwrap();
    let doc = dir.path().join("p43_inline.md");
    fs::write(
        &doc,
        concat!(
            "Text <!-- unclosed inline comment\n\n",
            "<!-- claimlock: live/after_blank.txt (exists) -->\n\n",
            "# Heading After Unclosed\n",
            "Body after unclosed.\n\n",
            "Text <!-- unclosed before heading\n",
            "# Heading After Inline\n",
            "```md\n",
            "<!-- claimlock: masked/fence_after_inline.txt (exists) -->\n",
            "```\n",
            "<!-- claimlock: live/after_inline_heading_and_fence.txt (exists) -->\n\n",
            "Text <!-- unclosed before type2\n",
            "<!-- claimlock: live/type2_interrupting_inline.txt (exists) -->\n\n",
            "Text <!-- unclosed before quote\n",
            "> <!-- claimlock: live/bq_interrupting_inline.txt (exists) -->\n\n",
            "Text <!-- unclosed before list\n",
            "- <!-- claimlock: live/list_interrupting_inline.txt (exists) -->\n\n",
            "Text <!--\n",
            "claimlock: live/inline_multiline.txt (exists)\n",
            "-->\n",
        ),
    )
    .unwrap();

    // Act
    let res = scan_file(dir.path(), "p43_inline.md").unwrap();
    let cached = crate::extractors::markdown_text::MarkdownCachedFile::new(
        fs::read_to_string(&doc).unwrap(),
    );
    let h1 = cached
        .extract(
            Some("heading-after-unclosed"),
            SliceKind::Body,
            "p43_inline.md",
        )
        .unwrap();
    let h2 = cached
        .extract(
            Some("heading-after-inline"),
            SliceKind::Body,
            "p43_inline.md",
        )
        .unwrap();

    // Assert
    assert_eq!(res.errors, Vec::new());
    let targets: Vec<String> = res
        .directives
        .iter()
        .map(crate::models::Directive::target)
        .collect();
    assert_eq!(
        targets,
        vec![
            "live/after_blank.txt",
            "live/after_inline_heading_and_fence.txt",
            "live/type2_interrupting_inline.txt",
            "live/bq_interrupting_inline.txt",
            "live/list_interrupting_inline.txt",
            "live/inline_multiline.txt",
        ]
    );
    assert!(h1.canonical.contains("Body after unclosed."));
    assert!(h2.canonical.contains("# Heading After Inline"));
}

#[test]
fn test_markdown_pass43_inline_comment_close_code_resume_and_html_block_interruptors() {
    // Arrange (Pass 43 #7, #8)
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("p43_code.md"),
        concat!(
            // #7: closing inline `<!--` mid-line resumes paragraph code-span tracking
            "Text <!--\n",
            "--> `open_code\n",
            "mid <!-- claimlock: masked/after_inline_close_code.txt (exists) -->\n",
            "    <!-- claimlock: masked/after_inline_close_4sp.txt (exists) -->\n",
            "close_code` <!-- claimlock: live/after_inline_close_code_end.txt (exists) -->\n\n",
            "Text <!--\n",
            "--> `open_same <!-- claimlock: masked/same_line_after_inline_close.txt (exists) -->\n",
            "close_same`\n\n",
            "Text <!--\n",
            "--> `unclosed_after_inline\n",
            "mid <!-- claimlock: live/after_unclosed_tick_post_inline.txt (exists) -->\n\n",
            // #8: HTML block openers (`<!--`, `<?`, `<!X`, `<![CDATA[`) at indent <= 3 interrupt paragraph
            "`unclosed <!-- claimlock: live/before_type2_html.txt (exists) -->\n",
            "<!--\n",
            "` -->\n\n",
            "`unclosed <!-- claimlock: live/before_pi_html.txt (exists) -->\n",
            "<?xml version=\"1.0\"?>\n",
            "`\n\n",
            "`unclosed <!-- claimlock: live/before_decl_html.txt (exists) -->\n",
            "<!DOCTYPE html>\n",
            "`\n\n",
            "`unclosed <!-- claimlock: live/before_cdata_html.txt (exists) -->\n",
            "<![CDATA[\n",
            "` ]]>\n",
        ),
    )
    .unwrap();

    // Act
    let res = scan_file(dir.path(), "p43_code.md").unwrap();

    // Assert
    assert_eq!(res.errors, Vec::new());
    let targets: Vec<String> = res
        .directives
        .iter()
        .map(crate::models::Directive::target)
        .collect();
    assert_eq!(
        targets,
        vec![
            "live/after_inline_close_code_end.txt",
            "live/after_unclosed_tick_post_inline.txt",
            "live/before_type2_html.txt",
            "live/before_pi_html.txt",
            "live/before_decl_html.txt",
            "live/before_cdata_html.txt",
        ]
    );
}

#[test]
fn test_markdown_pass44_20k_blank_lines_dos_linear() {
    use std::time::{Duration, Instant};

    // Arrange (#2): full markdown scanner on 20k list items + 20k blank lines completes in O(N) (<50ms)
    let dos_doc = format!(
        "{}{}{}",
        "- ".repeat(20_000),
        "x\n",
        "\n".repeat(20_000) + "<!-- claimlock: live/after_dos.txt (exists) -->\n"
    );

    // Act
    let start = Instant::now();
    let dos_raw = super::scan_markdown_or_html(&dos_doc, true);
    let elapsed = start.elapsed();

    // Assert
    assert!(
        elapsed < Duration::from_secs(2),
        "scan_markdown_or_html took too long on 20k blank lines: {elapsed:?}"
    );
    assert_eq!(dos_raw.len(), 1);
    assert_eq!(dos_raw[0].body, "live/after_dos.txt (exists)");
}

#[test]
fn test_markdown_pass44_type2_html_blocks_and_unclosed_inline_comments() {
    // Arrange (#6, #12, #23)
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("p44.md"),
        concat!(
            // #6a: Type 2 closes on first `-->` even with trailing unclosed `<!--`
            "<!-- first --> <!-- second\n\n",
            "# Heading\n\n",
            "<!-- claimlock: live/after_type2_reopen.txt (exists) -->\n\n",
            // #6b: Type 2 trailing text still sets BlankOrStart for following 4-space indented code
            "<!-- a --> b\n",
            "    <!-- claimlock: masked/after_type2_trailing_text.txt (exists) -->\n\n",
            // #6c: Two directives on one Type 2 line both extract
            "<!-- claimlock: live/one_line_a.txt (exists) --> <!-- claimlock: live/one_line_b.txt (exists) -->\n\n",
            // #6d: Closed Type 2 followed by unclosed directive on same line does not emit unclosed
            "<!-- first --> <!-- claimlock: masked/trailing_unclosed_type2.txt (exists)\n\n",
            // #12: Types 3, 4, 5 HTML blocks emit 0 directives inside and set BlankOrStart at close
            "<?\n<!-- claimlock: masked/pi.txt (exists) -->\n?>\n",
            "    <!-- claimlock: masked/indented_after_pi.txt (exists) -->\n\n",
            "<!DOCTYPE html\n<!-- claimlock: masked/decl.txt (exists) -->\n>\n",
            "    <!-- claimlock: masked/indented_after_decl.txt (exists) -->\n\n",
            "<![CDATA[\n<!-- claimlock: masked/cdata.txt (exists) -->\n]]>\n",
            "    <!-- claimlock: masked/indented_after_cdata.txt (exists) -->\n\n",
            // #23: Unclosed inline `<!--` emits 0 directives across blank, interruptor, or EOF
            "hello <!-- claimlock: masked/unclosed_blank.txt (exists)\n\n",
            "world\n\n",
            "hello <!-- claimlock: masked/unclosed_heading.txt (exists)\n",
            "# Interruptor\n\n",
            "- item <!-- claimlock: masked/unclosed_list.txt (exists)\n",
            "outside\n\n",
            "hello <!-- claimlock: live/closed_before_unclosed.txt (exists) --> mid <!-- claimlock: masked/unclosed_same_line.txt (exists)\n\n",
            // #23: Valid closed multiline comments still work 100%
            "<!-- claimlock: live/type2_multi.txt (exists)\n  desc -->\n\n",
            "<!--\n  claimlock: live/type2_indented_multi.txt (exists)\n-->\n\n",
            "hello <!-- claimlock: live/inline_multi_a.txt (exists)\n  desc -->\n\n",
            "hello <!--\n  claimlock: live/inline_multi_b.txt (exists)\n-->\n\n",
            "tail <!-- claimlock: masked/unclosed_eof.txt (exists)\n",
        ),
    )
    .unwrap();

    // Act
    let res = scan_file(dir.path(), "p44.md").unwrap();

    // Assert
    assert_eq!(res.errors, Vec::new());
    let targets: Vec<String> = res
        .directives
        .iter()
        .map(crate::models::Directive::target)
        .collect();
    assert_eq!(
        targets,
        vec![
            "live/after_type2_reopen.txt",
            "live/one_line_a.txt",
            "live/one_line_b.txt",
            "live/closed_before_unclosed.txt",
            "live/type2_multi.txt",
            "live/type2_indented_multi.txt",
            "live/inline_multi_a.txt",
            "live/inline_multi_b.txt",
        ]
    );
    assert_eq!(res.directives[3].claim_text, "hello  mid");
    assert_eq!(res.directives[6].claim_text, "hello");
}

#[test]
fn test_markdown_pass45_pending_inline_comment_30k_lines_perf_linear() {
    use std::time::{Duration, Instant};

    // Arrange (#4): 30,000 lines inside an unclosed inline comment (with directives on every line)
    // and a 30,000-line closed inline comment must both scan in strictly O(L) time.
    let mut unclosed_doc = String::from("Intro <!--\n");
    for i in 0..30_000 {
        writeln!(unclosed_doc, "claimlock: fake_{i}.txt (exists)").unwrap();
    }
    unclosed_doc.push_str("\n<!-- claimlock: live_after_30k.txt (exists) -->\n");

    let mut closed_doc = String::from("Intro <!--\n");
    for i in 0..30_000 {
        writeln!(closed_doc, "claimlock: closed_{i}.txt (exists)").unwrap();
    }
    closed_doc.push_str("-->\n");

    // Act
    let t0 = Instant::now();
    let unclosed_raw = super::scan_markdown_or_html(&unclosed_doc, true);
    let closed_raw = super::scan_markdown_or_html(&closed_doc, true);
    let elapsed = t0.elapsed();

    // Assert
    assert!(
        elapsed < Duration::from_secs(3),
        "30k-line PendingInlineComment scan took too long: {elapsed:?}"
    );
    assert_eq!(unclosed_raw.len(), 1);
    assert_eq!(unclosed_raw[0].body, "live_after_30k.txt (exists)");
    assert_eq!(
        closed_raw.len(),
        crate::scanner::MAX_DIRECTIVES_PER_FILE + 1
    );
}

#[test]
fn test_markdown_pass45_inline_html_tags_and_lazy_continuations() {
    // Arrange (#35a & #35b)
    let dir = TempDir::new().unwrap();
    let doc = dir.path().join("p45_inline_lazy.md");
    fs::write(
        &doc,
        concat!(
            "<a title=\"<!-- claimlock: fake_inline_attr.txt (exists) -->\">link</a>\n",
            "<a title=\"`\"> <!-- claimlock: live_after_tag_tick.txt (exists) --> `\n\n",
            "`code <!-- claimlock: fake_code_before_tag.txt (exists) --> <a title=\"`\">\n\n",
            "\\<a title=\"<!-- claimlock: live_escaped_tag.txt (exists) -->\">\n\n",
            "> `code\n",
            "text <!-- claimlock: fake_lazy_bq_code.txt (exists) -->`\n\n",
            "- `code\n",
            "text <!-- claimlock: fake_lazy_list_code.txt (exists) -->`\n\n",
            "> text <!--\n",
            "claimlock: live_lazy_bq_comment.txt (exists)\n",
            "-->\n\n",
            "- text <!--\n",
            "claimlock: live_lazy_list_comment.txt (exists)\n",
            "-->\n\n",
            "> text <!--\n",
            "claimlock: fake_lazy_interrupted.txt (exists)\n",
            "# Heading Interrupting Lazy\n",
            "-->\n",
        ),
    )
    .unwrap();

    // Act
    let res = scan_file(dir.path(), "p45_inline_lazy.md").unwrap();
    let cached = crate::extractors::markdown_text::MarkdownCachedFile::new(
        fs::read_to_string(&doc).unwrap(),
    );

    // Assert
    assert_eq!(res.errors, Vec::new());
    let targets: Vec<String> = res
        .directives
        .iter()
        .map(crate::models::Directive::target)
        .collect();
    assert_eq!(
        targets,
        vec![
            "live_after_tag_tick.txt",
            "live_escaped_tag.txt",
            "live_lazy_bq_comment.txt",
            "live_lazy_list_comment.txt",
        ]
    );
    assert!(
        cached
            .extract(
                Some("heading-interrupting-lazy"),
                SliceKind::Body,
                "p45_inline_lazy.md"
            )
            .is_ok()
    );
}

#[test]
fn test_markdown_pass45_type6_html_blocks_and_type1_cross_tag_close() {
    // Arrange (#35c & #35d)
    let dir = TempDir::new().unwrap();
    let doc = dir.path().join("p45_html_blocks.md");
    fs::write(
        &doc,
        concat!(
            "Text <!-- claimlock: fake_unclosed_before_div.txt (exists)\n",
            "<div>\n",
            "# Not A Heading\n",
            "<!-- claimlock: live_inside_div.txt (exists) -->\n",
            "-->\n",
            "</div>\n\n",
            "<div title=\"<!-- claimlock: fake_div_attr.txt (exists) -->\">\n",
            "# Not A Heading Two\n",
            "</div>\n\n",
            "`unclosed <!-- claimlock: live_before_div_tick.txt (exists) -->\n",
            "<div>\n",
            "`\n\n",
            "# Real Heading After Div\n",
            "Div body.\n\n",
            "<pre>\n",
            "<!-- claimlock: fake_inside_pre.txt (exists) -->\n",
            "</script>\n",
            "<!-- claimlock: live_after_pre_script_close.txt (exists) -->\n\n",
            "<style>\n",
            "# Not A Style Heading\n",
            "</TEXTAREA>\n",
            "# Real Heading After Style Cross Close\n",
            "Cross body.\n",
        ),
    )
    .unwrap();

    // Act
    let res = scan_file(dir.path(), "p45_html_blocks.md").unwrap();
    let cached = crate::extractors::markdown_text::MarkdownCachedFile::new(
        fs::read_to_string(&doc).unwrap(),
    );

    // Assert
    assert_eq!(res.errors, Vec::new());
    let targets: Vec<String> = res
        .directives
        .iter()
        .map(crate::models::Directive::target)
        .collect();
    assert_eq!(
        targets,
        vec![
            "live_inside_div.txt",
            "live_before_div_tick.txt",
            "live_after_pre_script_close.txt",
        ]
    );
    for missing in ["not-a-heading", "not-a-heading-two", "not-a-style-heading"] {
        assert!(
            cached
                .extract(Some(missing), SliceKind::Body, "p45_html_blocks.md")
                .is_err(),
            "expected heading #{missing} to be masked"
        );
    }
    assert!(
        cached
            .extract(
                Some("real-heading-after-div"),
                SliceKind::Body,
                "p45_html_blocks.md"
            )
            .unwrap()
            .canonical
            .contains("Div body.")
    );
    assert!(
        cached
            .extract(
                Some("real-heading-after-style-cross-close"),
                SliceKind::Body,
                "p45_html_blocks.md"
            )
            .unwrap()
            .canonical
            .contains("Cross body.")
    );
}

#[test]
fn test_markdown_pass46_type2_html_block_ignores_backticks_and_backslashes() {
    // Arrange (#23): CommonMark §4.6 Type 2 HTML block lines are raw HTML where backticks
    // and backslash escapes do not suppress `<!-- claimlock: ... -->` directives.
    let dir = TempDir::new().unwrap();
    let doc = dir.path().join("p46_type2.md");
    fs::write(
        &doc,
        concat!(
            "<!-- a\n",
            "--> `<!-- claimlock: p46_md_type2_multi_bt.txt (exists) -->`\n\n",
            "<!-- a --> `<!-- claimlock: p46_md_type2_single_bt.txt (exists) -->`\n\n",
            "<!-- a --> \\<!-- claimlock: p46_md_type2_single_bs.txt (exists) -->\n\n",
            "> <!-- a\n",
            "> --> `<!-- claimlock: p46_md_type2_bq_bt.txt (exists) -->`\n\n",
            "<!-- a --> <div title=\"<!-- claimlock: fake_md_type2_attr.txt (exists) -->\"> <!-- claimlock: p46_md_type2_after_tag.txt (exists) -->\n\n",
            // Negative controls: inline comments inside paragraphs STILL respect backticks & backslashes.
            "Prose <!-- a --> `<!-- claimlock: fake_md_inline_bt.txt (exists) -->`\n\n",
            "Prose <!-- a --> \\<!-- claimlock: fake_md_inline_bs.txt (exists) -->\n",
        ),
    )
    .unwrap();

    // Act
    let res = scan_file(dir.path(), "p46_type2.md").unwrap();

    // Assert
    assert_eq!(res.errors, Vec::new());
    let targets: Vec<String> = res
        .directives
        .iter()
        .map(crate::models::Directive::target)
        .collect();
    assert_eq!(
        targets,
        vec![
            "p46_md_type2_multi_bt.txt",
            "p46_md_type2_single_bt.txt",
            "p46_md_type2_single_bs.txt",
            "p46_md_type2_bq_bt.txt",
            "p46_md_type2_after_tag.txt",
        ]
    );
}

#[test]
fn test_markdown_pass48_type6_raw_text_multiline_inline_html_and_link_titles() {
    // Findings #14, #15, #16
    let dir = TempDir::new().unwrap();
    let doc = dir.path().join("p48.md");
    fs::write(
        &doc,
        concat!(
            // #14: Type 6 HTML blocks run HtmlLexState (masking <script>, <title>, <iframe>, <noframes>, CDATA, attrs)
            "<div>\n",
            "<script>\n",
            "var s = \"<!-- claimlock: fake_p48_md14_script.txt (exists) -->\";\n",
            "</script>\n",
            "<!-- claimlock: p48_md14_real_in_div.txt (exists) -->\n",
            "</div>\n\n",
            "<title>\n",
            "<!-- claimlock: fake_p48_md14_title.txt (exists) -->\n",
            "</title>\n\n",
            "<iframe>\n",
            "<!-- claimlock: fake_p48_md14_iframe.txt (exists) -->\n",
            "</iframe>\n\n",
            "<noframes>\n",
            "<!-- claimlock: fake_p48_md14_noframes.txt (exists) -->\n",
            "</noframes>\n\n",
            // #15: Multiline CommonMark §6.6 inline HTML tags, quoted attrs, PIs, decls, and CDATA
            "Hello <span\n",
            "  title=\"<!-- claimlock: fake_p48_md15_span.txt (exists) -->\">world</span>\n\n",
            "Hello <![CDATA[\n",
            "    <!-- claimlock: fake_p48_md15_cdata.txt (exists) -->\n",
            "]]>\n\n",
            "Hello <?xml\n",
            "  attr=\"<!-- claimlock: fake_p48_md15_pi.txt (exists) -->\"\n",
            "?> <!-- claimlock: p48_md15_after_pi.txt (exists) -->\n\n",
            "Hello <!DOCTYPE\n",
            "  foo \"<!-- claimlock: fake_p48_md15_decl.txt (exists) -->\">\n\n",
            // #15 negative control: unclosed inline HTML does not swallow later real comment
            "Hello <span\n",
            "  title=\"unclosed\n",
            "<!-- claimlock: p48_md15_after_unclosed.txt (exists) -->\n\n",
            // #16: Inline link/image destinations & titles + link reference definition titles
            "See [docs](https://example.com \"<!-- claimlock: fake_p48_md16_link_dq.txt (exists) -->\").\n\n",
            "See ![img](https://example.com '<!-- claimlock: fake_p48_md16_img_sq.txt (exists) -->').\n\n",
            "See [docs](https://example.com (<!-- claimlock: fake_p48_md16_link_paren.txt -->)).\n\n",
            "See [docs](https://example.com (<!-- claimlock: fake_p48_md16_link_paren_esc.txt \\(exists\\) -->)).\n\n",
            "See [multi](https://example.com\n",
            "  \"<!-- claimlock: fake_p48_md16_link_multi.txt (exists) -->\").\n\n",
            "[ref]: https://example.com \"<!-- claimlock: fake_p48_md16_refdef.txt (exists) -->\"\n\n",
            "[ref2]:\n",
            "  https://example.com\n",
            "  \"line1\n",
            "    <!-- claimlock: fake_p48_md16_refdef_multi.txt (exists) -->\n",
            "line3\"\n\n",
            // #16 ATX heading link title
            "# Heading [docs](https://example.com \"<!-- claimlock: fake_p48_md16_atx_link.txt (exists) -->\")\n\n",
            // #16 positive controls: comments outside links, inside link text, unclosed links, non-interrupting refdef
            "See [docs](https://example.com) <!-- claimlock: p48_md16_after_link.txt (exists) -->\n\n",
            "See [docs <!-- claimlock: p48_md16_in_link_text.txt (exists) -->](https://example.com)\n\n",
            "Unclosed [docs](https://example.com \"<!-- claimlock: p48_md16_unclosed_link.txt (exists) -->\"\n\n",
            "Paragraph cannot be interrupted\n",
            "[notref]: https://example.com \"<!-- claimlock: p48_md16_non_interrupting_refdef.txt (exists) -->\"\n",
        ),
    )
    .unwrap();

    let res = scan_file(dir.path(), "p48.md").unwrap();
    assert_eq!(res.errors, Vec::new());
    let targets: Vec<String> = res
        .directives
        .iter()
        .map(crate::models::Directive::target)
        .collect();
    assert_eq!(
        targets,
        vec![
            "p48_md14_real_in_div.txt",
            "p48_md15_after_pi.txt",
            "p48_md15_after_unclosed.txt",
            "p48_md16_after_link.txt",
            "p48_md16_in_link_text.txt",
            "p48_md16_unclosed_link.txt",
            "p48_md16_non_interrupting_refdef.txt",
        ]
    );
}

#[test]
fn test_markdown_pass49_type2_interrupts_para_before_indented_code_and_refdef() {
    use std::time::{Duration, Instant};

    // Finding #8: CommonMark §4.4/§4.6/§4.7 — closed Type 2 HTML blocks interrupt paragraphs so
    // following indented code blocks, inline link titles, and link ref defs do not merge.
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("p49_md8.md"),
        concat!(
            // Variant A: closed Type 2 + indented code with backtick + multiline link title
            "Paragraph 1\n",
            "<!-- -->\n",
            "    code `\n",
            "See [docs](https://example.com\n",
            "  \"<!-- claimlock: fake_p49_md8_var_a.txt (exists) -->\") `end`.\n\n",
            // Variant B: closed Type 2 + indented code + multiline link ref def
            "Paragraph 1\n",
            "<!-- -->\n",
            "    indented code\n",
            "[ref]: https://example.com\n",
            "  \"<!-- claimlock: fake_p49_md8_var_b.txt (exists) -->\"\n\n",
            // Variant C: unclosed backtick before Type 2 cannot pair across Type 2
            "Paragraph 1 `unclosed\n",
            "<!-- -->\n",
            "See [docs](https://example.com\n",
            "  \"<!-- claimlock: fake_p49_md8_var_c.txt (exists) -->\") `end`.\n\n",
            // Variant D: same inside blockquote
            "> Paragraph 1\n",
            "> <!-- -->\n",
            ">     code `\n",
            "> See [docs](https://example.com\n",
            ">   \"<!-- claimlock: fake_p49_md8_var_d.txt (exists) -->\") `end`.\n\n",
            // Variant E: closed Type 2 followed by ordered list `2.` starting indented code
            "Paragraph 1\n",
            "<!-- -->\n",
            "2.     code `\n",
            "See [docs](https://example.com\n",
            "  \"<!-- claimlock: fake_p49_md8_var_e.txt (exists) -->\") `end`.\n\n",
            // Positive control (CommonMark §4.6): col-0 `<!--` interrupts paragraph even after `<![CDATA[`
            "Hello <![CDATA[\n",
            "<!-- claimlock: p49_md8_type2_interrupts_cdata.txt (exists) -->\n",
            "]]>\n",
        ),
    )
    .unwrap();

    let res = scan_file(dir.path(), "p49_md8.md").unwrap();
    assert_eq!(res.errors, Vec::new());
    let targets: Vec<String> = res
        .directives
        .iter()
        .map(crate::models::Directive::target)
        .collect();
    assert_eq!(targets, vec!["p49_md8_type2_interrupts_cdata.txt"]);

    // Adversarial O(N) perf check: 10,000 alternating `<span` + Type 2 `<!-- -->` lines
    let mut adv = String::with_capacity(200_000);
    for _ in 0..10_000 {
        adv.push_str("<span\n<!-- -->\n");
    }
    adv.push_str("<!-- claimlock: p49_md8_after_adv.txt (exists) -->\n");
    let t0 = Instant::now();
    let raw = super::scan_markdown_or_html(&adv, true);
    let elapsed = t0.elapsed();
    assert_eq!(raw.len(), 1);
    assert_eq!(raw[0].body, "p49_md8_after_adv.txt (exists)");
    assert!(
        elapsed < Duration::from_secs(2),
        "expected O(N) scan on alternating <span / Type 2 lines, took {elapsed:?}"
    );
}

#[test]
fn test_markdown_claim_text_for_gfm_table_row_and_blank_separated_before_heading() {
    use std::fmt::Write as _;
    use std::time::{Duration, Instant};

    // Arrange
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("table_and_tabs.md"),
        concat!(
            "| Guardrail class | Description |\n",
            "|:---|:---|\n",
            "| `JsonExtractorOutputGuardrail` | Uses Jackson ObjectMapper to parse JSON. |\n",
            "<!-- claimlock: src/guardrail.java (deps) -->\n\n",
            "### Executable directory\n\n",
            "=== \"Windows\"\n\n",
            "    1. `%USERPROFILE%\\.local\\bin`\n\n",
            "<!-- claimlock: crates/uv-dirs/src/lib.rs#user_executable_directory (body) -->\n\n",
            "## Types of data\n\n",
            "<!-- claimlock: src/direct_heading.rs (exists) -->\n",
            "## Direct Heading Target\n",
        ),
    )
    .unwrap();

    // Act
    let res = scan_file(dir.path(), "table_and_tabs.md").unwrap();

    // Assert
    assert_eq!(res.errors, Vec::new());
    assert_eq!(res.directives.len(), 3);
    assert_eq!(
        res.directives[0].claim_text,
        "| `JsonExtractorOutputGuardrail` | Uses Jackson ObjectMapper to parse JSON. |"
    );
    assert_eq!(res.directives[1].claim_text, "=== \"Windows\"");
    assert_eq!(res.directives[2].claim_text, "## Direct Heading Target");

    // Adversarial O(N) perf check: huge paragraph + 2,000 blank-separated directives before heading
    let mut adv = String::with_capacity(400_000);
    for _ in 0..4_000 {
        adv.push_str("Paragraph line content repeated for preceding-claim cache test.\n");
    }
    for i in 0..2_000 {
        writeln!(adv, "\n<!-- claimlock: src/f{i}.rs (exists) -->").unwrap();
    }
    adv.push_str("\n## Next Heading\n");
    let t0 = Instant::now();
    let raw = super::scan_markdown_or_html(&adv, true);
    let elapsed = t0.elapsed();
    assert_eq!(raw.len(), 2_000);
    assert!(raw[0].claim_text.starts_with("Paragraph line content"));
    assert_eq!(raw[0].claim_text, raw[1_999].claim_text);
    assert!(
        elapsed < Duration::from_secs(2),
        "expected O(N) preceding-claim caching before heading, took {elapsed:?}"
    );
}
