use super::*;

#[test]
fn test_line_cursor_parses_setext_type1_html_and_tab_consumption() {
    assert!(LineCursor::from_raw("   ===").is_setext_underline(3));
    assert!(LineCursor::from_raw("-   ").is_setext_underline(3));
    assert!(!LineCursor::from_raw("    ---").is_setext_underline(3));
    assert!(!LineCursor::from_raw("- - -").is_setext_underline(3));

    assert!(matches!(
        LineCursor::from_raw("<SCRIPT>").parse_html_block_open(3),
        Some((HtmlBlockKind::Type1, _))
    ));
    assert!(matches!(
        LineCursor::from_raw("<pre class=\"x\">").parse_html_block_open(3),
        Some((HtmlBlockKind::Type1, _))
    ));
    assert!(
        LineCursor::from_raw("<prefix>")
            .parse_html_block_open(3)
            .is_none()
    );
    assert!(matches!(
        LineCursor::from_raw("<?php").parse_html_block_open(3),
        Some((HtmlBlockKind::Type3Pi, _))
    ));
    assert!(matches!(
        LineCursor::from_raw("<!DOCTYPE html").parse_html_block_open(3),
        Some((HtmlBlockKind::Type4Decl, _))
    ));
    assert!(matches!(
        LineCursor::from_raw("<![CDATA[").parse_html_block_open(3),
        Some((HtmlBlockKind::Type5Cdata, _))
    ));
    // Pass 45 #35(d): CommonMark §4.6 Type 1 cross-tag close
    assert!(line_closes_html_block("end</ScRiPt>", HtmlBlockKind::Type1));
    assert!(line_closes_html_block("?>", HtmlBlockKind::Type3Pi));
    assert!(line_closes_html_block(">", HtmlBlockKind::Type4Decl));
    assert!(line_closes_html_block("]]>", HtmlBlockKind::Type5Cdata));

    let mut cur = LineCursor::from_raw("\t> item");
    assert_eq!(cur.peek_ws_cols(), 4);
    cur.consume_ws_cols(2);
    assert_eq!(cur.peek_ws_cols(), 2);
    assert!(cur.try_strip_bq_marker());
    assert_eq!(cur.rest, "item");
}

#[test]
fn test_line_cursor_pass45_type1_cross_tag_and_type6_openers() {
    assert!(line_closes_html_block("end</pre>", HtmlBlockKind::Type1));
    assert!(line_closes_html_block("end</STYLE>", HtmlBlockKind::Type1));
    assert!(line_closes_html_block(
        "end</textarea>",
        HtmlBlockKind::Type1
    ));
    assert!(LineCursor::from_raw("<div>").is_type6_html_block_open(3));
    assert!(LineCursor::from_raw("   </TABLE>").is_type6_html_block_open(3));
    assert!(!LineCursor::from_raw("    <div>").is_type6_html_block_open(3));
}
