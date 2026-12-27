use std::fs;

use tempfile::TempDir;

use super::*;
use crate::extractors::markdown_text::parse_markdown_list_marker_col;
use crate::extractors::markdown_text::tests::MarkdownExtractor;
use crate::models::SliceKind;

#[test]
fn test_list_marker_parser_commonmark_spaces_tabs_eol_and_thematic_breaks() {
    // Arrange & Assert (#7): 1..=4 cols, >=5 cols indented code, empty at EOL, thematic breaks
    assert_eq!(parse_markdown_list_marker_col("- item"), Some(2));
    assert_eq!(parse_markdown_list_marker_col("-   item"), Some(4));
    assert_eq!(parse_markdown_list_marker_col("100.   item"), Some(7));
    assert_eq!(parse_markdown_list_marker_col("-\titem"), Some(4));
    assert_eq!(parse_markdown_list_marker_col("-     code"), Some(2));
    assert_eq!(parse_markdown_list_marker_col("-\t\tcode"), Some(2));
    assert_eq!(parse_markdown_list_marker_col("10. \tcode"), Some(4));
    assert_eq!(parse_markdown_list_marker_col("-"), Some(2));
    assert_eq!(parse_markdown_list_marker_col("-   "), Some(2));
    assert_eq!(parse_markdown_list_marker_col("1."), Some(3));
    assert_eq!(parse_markdown_list_marker_col("- - -"), None);
    assert_eq!(parse_markdown_list_marker_col("* * *"), None);
    assert_eq!(parse_markdown_list_marker_col("___"), None);
    assert_eq!(parse_markdown_list_marker_col("- ---"), None);
}

#[test]
fn test_markdown_pass39_list_indented_code_and_thematic_breaks() {
    let dir = TempDir::new().unwrap();
    let f7 = dir.path().join("f7.md");
    fs::write(
        &f7,
        concat!(
            "-   ```md\n",
            "    <!-- claimlock: hidden_2sp_fence.txt (exists) -->\n",
            "    ```\n",
            "-     ```md\n",
            "      <!-- claimlock: hidden_5sp_code.txt (exists) -->\n",
            "-\n",
            "      <!-- claimlock: hidden_eol_code.txt (exists) -->\n",
            "- - -\n",
            "    <!-- claimlock: hidden_after_hr.txt (exists) -->\n",
            "- item\n",
            "  <!-- claimlock: live_item.txt (exists) -->\n",
        ),
    )
    .unwrap();
    let scan7 =
        crate::scanner::scan_repo_with_limit(dir.path(), &["f7.md".to_owned()], 1024 * 1024)
            .unwrap();
    let targets7: Vec<String> = scan7
        .directives
        .iter()
        .map(crate::models::Directive::target)
        .collect();
    assert_eq!(targets7, vec!["live_item.txt"]);
}

#[test]
fn test_markdown_pass39_nested_list_stack_and_prev_blank_transitions() {
    let dir = TempDir::new().unwrap();
    let f8 = dir.path().join("f8.md");
    fs::write(
        &f8,
        concat!(
            "100. outer\n",
            "     - inner\n",
            "       ```md\n",
            "       # FakeNestedHeading\n",
            "       <!-- claimlock: hidden_nested_fence.txt (exists) -->\n",
            "       ```\n\n",
            "     <!-- claimlock: outer_live.txt (exists) -->\n",
        ),
    )
    .unwrap();
    let scan8 =
        crate::scanner::scan_repo_with_limit(dir.path(), &["f8.md".to_owned()], 1024 * 1024)
            .unwrap();
    let targets8: Vec<String> = scan8
        .directives
        .iter()
        .map(crate::models::Directive::target)
        .collect();
    assert_eq!(targets8, vec!["outer_live.txt"]);
    assert!(
        MarkdownExtractor::extract(&f8, "f8.md", Some("fakenestedheading"), SliceKind::Body)
            .is_err()
    );

    let f10 = dir.path().join("f10.md");
    fs::write(
        &f10,
        concat!(
            "100. outer\n",
            "     ```md\n",
            "     fenced\n",
            "\n",
            "    <!-- claimlock: hidden_dedent_after_blank.txt (exists) -->\n\n",
            "```\n",
            "code\n",
            "```\n",
            "    <!-- claimlock: hidden_after_close_fence.txt (exists) -->\n\n",
            "# Heading\n",
            "    <!-- claimlock: hidden_after_atx.txt (exists) -->\n\n",
            "***\n",
            "    <!-- claimlock: hidden_after_stars_hr.txt (exists) -->\n\n",
            "___\n",
            "    <!-- claimlock: hidden_after_underscores_hr.txt (exists) -->\n\n",
            "<!-- claimlock: live_end.txt (exists) -->\n",
        ),
    )
    .unwrap();
    let scan10 =
        crate::scanner::scan_repo_with_limit(dir.path(), &["f10.md".to_owned()], 1024 * 1024)
            .unwrap();
    let targets10: Vec<String> = scan10
        .directives
        .iter()
        .map(crate::models::Directive::target)
        .collect();
    assert_eq!(targets10, vec!["live_end.txt"]);
}

#[test]
fn test_markdown_line_mask_atx_heading_unclosed_html_comment_does_not_leak_past_eol() {
    // Arrange (Pass 40 #9): CommonMark §4.2 ATX headings terminate at EOL, so an unclosed `<!--`
    // on a top-level or list-item ATX heading must never set `inside_html_comment` on later lines.
    let lines = [
        "# Top Heading <!-- unclosed",
        "## Visible Heading",
        "- # List Heading <!-- also unclosed",
        "Body after list heading",
        "<!--",
        "# Heading Inside Multiline Comment <!-- unclosed",
        "-->",
        "## After Multiline Comment",
    ];

    // Act
    let mask = scan_markdown_line_mask(&lines);

    // Assert
    assert_eq!(
        mask.inside_html_comment,
        vec![false, false, false, false, false, true, true, false]
    );
    assert_eq!(
        mask.atx_heading,
        vec![true, true, true, false, false, false, false, true]
    );
}

#[test]
fn test_markdown_pass41_blockquote_line_mask_scoping_and_tabs() {
    // Arrange (Pass 41 #9): blockquotes strip 0..=3 leading spaces + `>` + optional space or
    // 1-column tab stop, scope fence/comment/list/indented state per depth, and reset on exit.
    let fence_lines = [
        "> ```md",
        "> > not nested inside fence",
        "> ```",
        "> <!-- unclosed",
        "",
        "# Real Heading",
        "> # Callout <!-- unclosed",
        "> <!-- live comment -->",
        "> > ```md",
        "> > nested fence",
        "> exited nested fence",
        ">     paragraph continuation not indented code",
        ">",
        ">     indented code",
        "> -\t```md",
        "> \thidden tab list fence",
        "> \t```",
        "> live after tab list fence",
        "   >\t# Tab Heading",
        ">\t\tindented via two tabs",
        "```md",
        "> literal gt inside top fence",
        "```",
    ];

    // Act
    let mask = scan_markdown_line_mask(&fence_lines);

    // Assert
    assert_eq!(
        mask.code_or_frontmatter,
        vec![
            true, true, true, false, false, false, false, false, true, true, false, false, false,
            true, true, true, true, false, false, true, true, true, true,
        ]
    );
    assert_eq!(
        mask.inside_html_comment,
        vec![
            false, false, false, false, false, false, false, false, false, false, false, false,
            false, false, false, false, false, false, false, false, false, false, false,
        ]
    );
    assert_eq!(
        mask.atx_heading,
        vec![
            false, false, false, false, false, true, true, false, false, false, false, false,
            false, false, false, false, false, false, true, false, false, false, false,
        ]
    );
    assert_eq!(
        mask.bq_depths,
        vec![
            1, 1, 1, 1, 0, 0, 1, 1, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0
        ]
    );

    // Unclosed multiline comment inside blockquote masks inner lines and resets on depth drop
    let comment_lines = [
        "> <!--",
        "> # Hidden Heading",
        ">",
        "Real prose after leaving quote",
        "<!--",
        "> quoted line inside top-level comment",
        "-->",
    ];
    let comment_mask = scan_markdown_line_mask(&comment_lines);
    assert_eq!(
        comment_mask.inside_html_comment,
        vec![false, true, true, false, false, true, true]
    );
    assert_eq!(comment_mask.bq_depths, vec![1, 1, 1, 0, 0, 0, 0]);
}

#[test]
fn test_markdown_pass42_h17_interleaved_same_line_list_markers_and_list_blockquotes() {
    // Arrange (Pass 42 #17 / H17): `- - item`, `- - ```md`, `- > ```md`, `10. item\n\n    > ...`
    let lines = [
        "- - ```md",
        "    # FakeNestedListHeading",
        "    ```",
        "  - live item in outer list",
        "- > ```md",
        "  > # FakeListBqHeading",
        "  > ```",
        "10. item",
        "",
        "    > <!-- unclosed inside list blockquote",
        "    > still masked",
        "",
        "# Real Heading After List Blockquote",
        "10. item2",
        "",
        "    > ```md",
        "    > # Fake10BqHeading",
        "    > ```",
        "    live in 10",
    ];

    // Act
    let mask = scan_markdown_line_mask(&lines);

    // Assert
    assert_eq!(
        mask.code_or_frontmatter,
        vec![
            true, true, true, false, true, true, true, false, false, false, false, false, false,
            false, false, true, true, true, false,
        ]
    );
    assert_eq!(
        mask.inside_html_comment,
        vec![
            false, false, false, false, false, false, false, false, false, false, true, false,
            false, false, false, false, false, false, false,
        ]
    );
    assert_eq!(
        mask.atx_heading,
        vec![
            false, false, false, false, false, false, false, false, false, false, false, false,
            true, false, false, false, false, false, false,
        ]
    );
    assert_eq!(
        mask.bq_depths,
        vec![0, 0, 0, 0, 1, 1, 1, 0, 0, 1, 1, 0, 0, 0, 0, 1, 1, 1, 0]
    );
    assert_eq!(mask.bq_content_starts[4], 4);
    assert_eq!(mask.bq_content_starts[9], 6);
    assert_eq!(mask.bq_content_starts[15], 6);
}

#[test]
fn test_markdown_pass42_h18_all_six_commonmark_boundary_cases() {
    // Arrange (Pass 42 #18 / H18):
    // 1. Setext underline `-` / `--` / `===` in paragraph does not open list item; next 4-sp is indented code
    // 2. Empty list item + blank line (`-\n\n`) pops empty item
    // 3. Non-`1.` ordered list (`2. x`) cannot interrupt paragraph
    // 4. List-scoped fence closed on dedent sets `prev_blank_or_start = true`
    // 5. Type 2 HTML comment block closing sets `prev_blank_or_start = true`
    // 6. Unclosed `<!--` inside list closes on dedent instead of leaking
    let lines = [
        "Setext Heading",
        "-",
        "    indented after setext",
        "",
        "-",
        "",
        "  live two spaces after empty list item",
        "",
        "Paragraph start",
        "2. not a list interrupting paragraph",
        "  live not in list",
        "",
        "100. outer",
        "     ```md",
        "     fenced",
        "    indented code right after dedent-closed fence",
        "",
        "<!--",
        "multiline type 2 comment",
        "-->",
        "    indented code after multiline type 2 comment",
        "",
        "<!-- single line type 2 comment -->",
        "    indented code after single-line type 2 comment",
        "",
        "- <!-- unclosed in list",
        "  still in list comment",
        "# Real Heading After Dedent",
    ];

    // Act
    let mask = scan_markdown_line_mask(&lines);

    // Assert
    assert_eq!(
        mask.code_or_frontmatter,
        vec![
            false, false, true, false, false, false, false, false, false, false, false, false,
            false, true, true, true, false, false, false, false, true, false, false, true, false,
            false, false, false,
        ]
    );
    assert_eq!(
        mask.inside_html_comment,
        vec![
            false, false, false, false, false, false, false, false, false, false, false, false,
            false, false, false, false, false, false, true, true, false, false, false, false,
            false, false, true, false,
        ]
    );
    assert_eq!(
        mask.atx_heading,
        vec![
            false, false, false, false, false, false, false, false, false, false, false, false,
            false, false, false, false, false, false, false, false, false, false, false, false,
            false, false, false, true,
        ]
    );
}

#[test]
fn test_markdown_pass42_h19_type1_html_blocks_and_multiline_code_spans() {
    // Arrange (Pass 42 #19 / H19)
    let lines = [
        "<SCRIPT>",
        "const x = \"<!--\";",
        "# Fake Script Heading",
        "</script>",
        "<pre># Fake Pre</pre>",
        "<textarea>",
        "<!-- unclosed inside textarea",
        "</TEXTAREA>",
        "<style>",
        "/* <!-- */",
        "</style>",
        "# Real Heading After Type1",
        "See `open",
        "text <!--",
        "close` end.",
        "# Real Heading Not Swallowed By Code Span",
        "See `open2",
        "    <!-- fake inside code span",
        "close2`",
        "<!-- real after multiline code span -->",
    ];

    // Act
    let mask = scan_markdown_line_mask(&lines);

    // Assert
    assert_eq!(
        mask.code_or_frontmatter,
        vec![
            true, true, true, true, true, true, true, true, true, true, true, false, false, false,
            false, false, false, false, false, false,
        ]
    );
    assert_eq!(mask.inside_html_comment, vec![false; lines.len()]);
    assert_eq!(
        mask.atx_heading,
        vec![
            false, false, false, false, false, false, false, false, false, false, false, true,
            false, false, false, true, false, false, false, false,
        ]
    );
    assert_eq!(mask.code_ticks_in[13], 1);
    assert_eq!(mask.code_ticks_in[17], 1);
    assert_eq!(mask.code_ticks_in[19], 0);
}

#[test]
fn test_markdown_pass43_inline_unclosed_comments_code_span_resume_and_html_interruptors() {
    // Arrange (Pass 43 #2, #7, #8):
    // 1. Unclosed inline `<!--` (`is_type2: false`) ends on blank lines and paragraph interruptors
    //    (ATX, fence, Setext underline, thematic break, HTML block openers, blockquote, list)
    //    while Type 2 `<!--` still spans blank lines and suppresses headings.
    // 2. Closing inline `<!--` mid-line resumes paragraph code-span tracking (`code_ticks_in`).
    // 3. HTML block openers (`<!--`, `<?`, `<!X`, `<![CDATA[`) at indent <= 3 interrupt paragraphs
    //    so lookahead `compute_para_closing_runs` does not pair backticks across them.
    let lines = [
        "Text <!-- unclosed before blank",  // 0
        "",                                 // 1: closes inline comment
        "# Heading After Blank",            // 2: visible ATX heading
        "Text <!-- unclosed before atx",    // 3
        "# Heading After Inline",           // 4: interrupts inline comment
        "Text <!-- unclosed before setext", // 5
        "-",                                // 6: Setext underline interrupts inline comment
        "    indented code after setext",   // 7: indented code
        "",                                 // 8
        "<!--",                             // 9: Type 2 comment
        "",                                 // 10: blank line inside Type 2
        "# Hidden Inside Type 2",           // 11: still inside Type 2
        "-->",                              // 12: closes Type 2
        "Text <!--",                        // 13: inline comment
        "--> `open_code",                   // 14: closes inline, opens multiline code span
        "mid <!-- masked inside code -->",  // 15: code_ticks_in == 1
        "close_code`",                      // 16: closes code span
        "",                                 // 17
        "`unclosed <!-- live -->",          // 18: paragraph interrupted by Type 2 `<!--` on line 19
        "<!--",                             // 19: Type 2 interrupts paragraph
        "` -->",      // 20: backtick inside HTML block must not pair with line 18
        "",           // 21
        "`unclosed2", // 22: interrupted by `<?`
        "<?xml version=\"1.0\"?>", // 23
        "`",          // 24
        "",           // 25
        "`unclosed3", // 26: interrupted by `<!DOCTYPE`
        "<!DOCTYPE html>", // 27
        "`",          // 28
        "",           // 29
        "`unclosed4", // 30: interrupted by `<![CDATA[`
        "<![CDATA[",  // 31
        "` ]]>",      // 32
    ];

    // Act
    let mask = scan_markdown_line_mask(&lines);

    // Assert (#2)
    assert!(!mask.inside_html_comment[1]);
    assert!(mask.atx_heading[2]);
    assert!(!mask.inside_html_comment[2]);
    assert!(mask.atx_heading[4]);
    assert!(!mask.inside_html_comment[4]);
    assert!(!mask.inside_html_comment[6]);
    assert!(mask.code_or_frontmatter[7]);
    assert!(mask.inside_html_comment[10]);
    assert!(mask.inside_html_comment[11]);
    assert!(!mask.atx_heading[11]);
    assert!(mask.inside_html_comment[12]);

    // Assert (#7)
    assert!(mask.inside_html_comment[14]);
    assert_eq!(mask.code_ticks_in[14], 0);
    assert!(mask.para_closing_runs[14].is_some());
    assert!(!mask.inside_html_comment[15]);
    assert_eq!(mask.code_ticks_in[15], 1);
    assert_eq!(mask.code_ticks_in[16], 1);

    // Assert (#8): none of the unclosed backticks before HTML block openers pair past the opener
    assert_eq!(mask.code_ticks_in[18], 0);
    assert_eq!(mask.para_closing_runs[18], None);
    assert_eq!(mask.code_ticks_in[19], 0);
    assert!(mask.inside_html_comment[20]);
    assert_eq!(mask.para_closing_runs[22], None);
    assert_eq!(mask.para_closing_runs[26], None);
    assert_eq!(mask.para_closing_runs[30], None);
}

#[test]
fn test_markdown_pass44_blank_line_dos_type2_html_and_types_3_4_5() {
    use std::time::{Duration, Instant};

    // Arrange (#2): 20,000 nested list items followed by 20,000 blank lines must run in O(N) (<50ms)
    let dos_doc = format!(
        "{}{}{}",
        "- ".repeat(20_000),
        "x\n",
        "\n".repeat(20_000) + "<!-- claimlock: t.md -->\n"
    );
    let dos_lines: Vec<&str> = dos_doc.split('\n').collect();

    // Act (#2)
    let start = Instant::now();
    let dos_mask = scan_markdown_line_mask(&dos_lines);
    let elapsed = start.elapsed();

    // Assert (#2)
    assert!(
        elapsed < Duration::from_millis(50),
        "scan_markdown_line_mask took too long on 20k blank lines: {elapsed:?}"
    );
    let last_directive_idx = dos_lines.len() - 2;
    assert!(!dos_mask.code_or_frontmatter[last_directive_idx]);
    assert!(!dos_mask.inside_html_comment[last_directive_idx]);

    // Arrange (#6 & #12): Type 2 re-open/trailing-text & Types 3/4/5 HTML blocks
    let html_lines = [
        "<!-- first --> <!-- second",             // 0: closes Type 2 on line 0
        "",                                       // 1
        "# Heading After First Type2",            // 2: must be live ATX heading
        "<!-- a --> b",                           // 3: closes Type 2 with BlankOrStart despite `b`
        "    <!-- claimlock: indented.md -->",    // 4: indented code!
        "<!--",                                   // 5: multiline Type 2 open
        "first --> <!-- second",                  // 6: closes Type 2 on line 6
        "",                                       // 7
        "# Heading After Multi Type2",            // 8: must be live ATX heading
        "<?",                                     // 9: Type 3 open
        "# Fake In PI",                           // 10: masked
        "?>",                                     // 11: Type 3 close -> BlankOrStart
        "    <!-- claimlock: after_pi.md -->",    // 12: indented code!
        "<!DOCTYPE html",                         // 13: Type 4 open
        "# Fake In Decl",                         // 14: masked
        ">",                                      // 15: Type 4 close -> BlankOrStart
        "    <!-- claimlock: after_decl.md -->",  // 16: indented code!
        "<![CDATA[",                              // 17: Type 5 open
        "# Fake In CDATA",                        // 18: masked
        "]]>",                                    // 19: Type 5 close -> BlankOrStart
        "    <!-- claimlock: after_cdata.md -->", // 20: indented code!
        "# Live End Heading",                     // 21: live ATX heading
    ];

    // Act (#6 & #12)
    let mask = scan_markdown_line_mask(&html_lines);

    // Assert (#6 & #12)
    assert!(!mask.type2_comment_open_out[0]);
    assert!(!mask.inside_html_comment[1]);
    assert!(mask.atx_heading[2]);
    assert!(mask.code_or_frontmatter[4]);
    assert!(!mask.type2_comment_open_out[6]);
    assert!(!mask.inside_html_comment[7]);
    assert!(mask.atx_heading[8]);

    for idx in [9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20] {
        assert!(mask.code_or_frontmatter[idx], "line {idx} should be masked");
    }
    assert!(!mask.atx_heading[10]);
    assert!(!mask.atx_heading[14]);
    assert!(!mask.atx_heading[18]);
    assert!(mask.atx_heading[21]);
}

#[test]
fn test_markdown_pass46_type2_and_type6_mark_in_raw_html_block() {
    // #23: Type 2 single-line, multiline opening/blank/closing, and Type 6 lines all set
    // `in_raw_html_block`, while inline comments in paragraphs leave it false.
    let lines = [
        "<!-- a --> `<!-- b -->`",      // 0: single-line Type 2
        "<!-- multi",                   // 1: multiline Type 2 open
        "",                             // 2: blank inside Type 2
        "--> `<!-- c -->`",             // 3: multiline Type 2 close
        "<div>",                        // 4: Type 6 open
        "`<!-- d -->`",                 // 5: Type 6 body
        "",                             // 6: ends Type 6
        "Prose <!-- inline --> `<!--`", // 7: inline comment in paragraph
    ];
    let mask = scan_markdown_line_mask(&lines);
    assert_eq!(
        mask.in_raw_html_block,
        vec![true, true, true, true, true, true, false, false]
    );
}
