use std::time::{Duration, Instant};

use super::*;

fn skip_at(line: &str, pos: usize) -> Option<usize> {
    let bytes = line.as_bytes();
    let idx = InlineHtmlLineIndex::build(bytes);
    try_skip_inline_html_tag(bytes, pos, &idx)
}

#[test]
fn test_inline_html_tag_matching_commonmark_6_6() {
    // Open tags with quoted and unquoted attributes
    assert_eq!(
        skip_at("<a title=\"<!-- claimlock: fake.txt -->\">", 0),
        Some(40)
    );
    assert_eq!(skip_at("<a title='`'>", 0), Some(13));
    assert_eq!(skip_at("<img src=a.png alt=\"x\" />", 0), Some(25));
    assert_eq!(skip_at("<span data-x = '1' disabled>", 0), Some(28));

    // Close tags, PI, Declaration, CDATA
    assert_eq!(skip_at("</a>", 0), Some(4));
    assert_eq!(skip_at("</span \t>", 0), Some(9));
    assert_eq!(skip_at("<?xml version=\"1.0\"?>", 0), Some(21));
    assert_eq!(skip_at("<!DOCTYPE html>", 0), Some(15));
    assert_eq!(skip_at("<![CDATA[<!-- fake -->]]>", 0), Some(25));

    // Rejects non-tags, comments, unclosed quotes, missing ws before attr, invalid unquoted chars
    assert_eq!(skip_at("<!-- comment -->", 0), None);
    assert_eq!(skip_at("< b>", 0), None);
    assert_eq!(skip_at("<a title=\"unclosed>", 0), None);
    assert_eq!(skip_at("<a href=foo`bar>", 0), None);
    assert_eq!(skip_at("<a\"x\">", 0), None);
}

#[test]
fn test_inline_html_tag_matching_adversarial_unclosed_is_linear() {
    let payload = format!("{}{}>", "<a x=\"".repeat(10_000), "<b y='".repeat(10_000));
    let bytes = payload.as_bytes();
    let start = Instant::now();
    let idx = InlineHtmlLineIndex::build(bytes);
    let mut pos = 0usize;
    while let Some(rel) = memchr(b'<', &bytes[pos..]) {
        let hit = pos + rel;
        pos = try_skip_inline_html_tag(bytes, hit, &idx).unwrap_or(hit + 1);
    }
    let elapsed = start.elapsed();
    assert!(
        elapsed < Duration::from_secs(2),
        "adversarial inline HTML scan took too long: {elapsed:?}"
    );
}

#[test]
fn test_type6_html_block_open_commonmark_4_6() {
    for valid in [
        "<div>",
        "</DIV>",
        "<div class=\"x\">",
        "<div/>",
        "<div",
        "<table>",
        "<p>",
        "<section>",
        "<details>",
        "<summary>",
        "<hr/>",
        "<h1>",
        "<search>",
    ] {
        assert!(is_type6_html_block_open(valid), "expected Type 6: {valid}");
    }
    for invalid in [
        "<span>",
        "<a href=\"x\">",
        "<divider>",
        "<p-custom>",
        "<script>",
        "<pre>",
        "<style>",
        "<textarea>",
        "<!-- comment -->",
        "div>",
    ] {
        assert!(
            !is_type6_html_block_open(invalid),
            "expected non-Type 6: {invalid}"
        );
    }
}

#[test]
fn test_strip_inline_mdx_comments_linear_and_handles_lone_backtick_and_escapes() {
    // Lone backtick and backslash-escaped braces/backticks
    assert_eq!(
        strip_inline_mdx_comments("Use ` backtick {/* claimlock: a.rs (exists) */}"),
        "Use ` backtick "
    );
    assert_eq!(
        strip_inline_mdx_comments("Title \\{/* literal */} {/* claimlock: a.rs (exists) */}"),
        "Title \\{/* literal */} "
    );
    assert_eq!(
        strip_inline_mdx_comments("Code `{/* literal */}` {/* strip */}"),
        "Code `{/* literal */}` "
    );

    // Adversarial unclosed `{/*` payload must complete in linear time
    let payload = "{/*".repeat(50_000);
    let start = Instant::now();
    let stripped = strip_inline_mdx_comments(&payload);
    let elapsed = start.elapsed();
    assert_eq!(stripped.len(), payload.len());
    assert!(
        elapsed < Duration::from_secs(2),
        "adversarial strip_inline_mdx_comments took too long: {elapsed:?}"
    );
}
