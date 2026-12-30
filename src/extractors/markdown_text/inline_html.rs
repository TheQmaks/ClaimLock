use std::collections::HashMap;

use memchr::{memchr, memmem, memrchr};

use super::{compute_last_backtick_run_positions, count_backtick_run, is_backslash_escaped};

/// Precomputed reverse needle positions on a single line so inline HTML tag matching stays
/// strictly O(N) even on adversarial inputs with thousands of unclosed `<tag attr="...` sequences.
pub(super) struct InlineHtmlLineIndex {
    pub(super) gt: Option<usize>,
    pub(super) dq: Option<usize>,
    pub(super) sq: Option<usize>,
    pi_close: Option<usize>,
    cdata_close: Option<usize>,
}

impl InlineHtmlLineIndex {
    pub(super) fn build(bytes: &[u8]) -> Self {
        Self {
            gt: memrchr(b'>', bytes),
            dq: memrchr(b'"', bytes),
            sq: memrchr(b'\'', bytes),
            pi_close: memmem::rfind(bytes, b"?>"),
            cdata_close: memmem::rfind(bytes, b"]]>"),
        }
    }
}

/// Attempts to match a single-line `CommonMark` §6.6 raw HTML construct at `bytes[pos] == b'<'`
/// (excluding HTML comments `<!--`, which are handled separately by the comment scanner):
/// open tag, closing tag, processing instruction, declaration, or CDATA section.
/// Returns the byte offset immediately after the closing delimiter on match.
pub(super) fn try_skip_inline_html_tag(
    bytes: &[u8],
    pos: usize,
    idx: &InlineHtmlLineIndex,
) -> Option<usize> {
    try_skip_inline_html_tag_impl(bytes, pos, idx, false)
}

/// Multiline `CommonMark` §6.6 variant that also permits line endings (`\n`/`\r`) as tag
/// whitespace across lines within the same paragraph.
pub(super) fn try_skip_inline_html_tag_multiline(
    bytes: &[u8],
    pos: usize,
    idx: &InlineHtmlLineIndex,
) -> Option<usize> {
    try_skip_inline_html_tag_impl(bytes, pos, idx, true)
}

fn try_skip_inline_html_tag_impl(
    bytes: &[u8],
    pos: usize,
    idx: &InlineHtmlLineIndex,
    allow_newlines: bool,
) -> Option<usize> {
    if bytes.get(pos) != Some(&b'<') || bytes[pos..].starts_with(b"<!--") {
        return None;
    }
    let last_gt = idx.gt?;
    if last_gt <= pos {
        return None;
    }
    let next = *bytes.get(pos + 1)?;
    if next.is_ascii_alphabetic() {
        return match_open_tag(bytes, pos, idx, allow_newlines);
    }
    if next == b'/' {
        return match_close_tag(bytes, pos, allow_newlines);
    }
    if next == b'?' {
        let last_pi = idx.pi_close?;
        if last_pi < pos + 2 {
            return None;
        }
        return memmem::find(&bytes[pos + 2..], b"?>").map(|rel| pos + 2 + rel + 2);
    }
    if next == b'!' {
        if bytes[pos..].starts_with(b"<![CDATA[") {
            let last_cdata = idx.cdata_close?;
            if last_cdata < pos + 9 {
                return None;
            }
            return memmem::find(&bytes[pos + 9..], b"]]>").map(|rel| pos + 9 + rel + 3);
        }
        if bytes.get(pos + 2).is_some_and(u8::is_ascii_alphabetic) {
            return memchr(b'>', &bytes[pos + 3..]).map(|rel| pos + 3 + rel + 1);
        }
    }
    None
}

fn match_open_tag(
    bytes: &[u8],
    pos: usize,
    idx: &InlineHtmlLineIndex,
    allow_newlines: bool,
) -> Option<usize> {
    let mut p = pos + 2;
    while p < bytes.len() && is_tag_name_cont(bytes[p]) {
        p += 1;
    }
    loop {
        let ws_start = p;
        while p < bytes.len() && is_tag_ws(bytes[p], allow_newlines) {
            p += 1;
        }
        let saw_ws = p > ws_start;
        match bytes.get(p).copied()? {
            b'>' => return Some(p + 1),
            b'/' => {
                return (bytes.get(p + 1) == Some(&b'>')).then_some(p + 2);
            }
            b if saw_ws && is_attr_name_start(b) => {
                p += 1;
                while p < bytes.len() && is_attr_name_cont(bytes[p]) {
                    p += 1;
                }
                let after_name = p;
                while p < bytes.len() && is_tag_ws(bytes[p], allow_newlines) {
                    p += 1;
                }
                if bytes.get(p) == Some(&b'=') {
                    p += 1;
                    while p < bytes.len() && is_tag_ws(bytes[p], allow_newlines) {
                        p += 1;
                    }
                    p = match_attr_value(bytes, p, idx)?;
                } else {
                    p = after_name;
                }
            }
            _ => return None,
        }
    }
}

fn match_attr_value(bytes: &[u8], p: usize, idx: &InlineHtmlLineIndex) -> Option<usize> {
    match bytes.get(p).copied()? {
        b'"' => {
            if idx.dq.is_none_or(|l| l <= p) {
                return None;
            }
            memchr(b'"', &bytes[p + 1..]).map(|rel| p + 1 + rel + 1)
        }
        b'\'' => {
            if idx.sq.is_none_or(|l| l <= p) {
                return None;
            }
            memchr(b'\'', &bytes[p + 1..]).map(|rel| p + 1 + rel + 1)
        }
        b if is_unquoted_attr_char(b) => {
            let mut end = p + 1;
            while end < bytes.len() && is_unquoted_attr_char(bytes[end]) {
                end += 1;
            }
            Some(end)
        }
        _ => None,
    }
}

fn match_close_tag(bytes: &[u8], pos: usize, allow_newlines: bool) -> Option<usize> {
    if !bytes.get(pos + 2).is_some_and(u8::is_ascii_alphabetic) {
        return None;
    }
    let mut p = pos + 3;
    while p < bytes.len() && is_tag_name_cont(bytes[p]) {
        p += 1;
    }
    while p < bytes.len() && is_tag_ws(bytes[p], allow_newlines) {
        p += 1;
    }
    (bytes.get(p) == Some(&b'>')).then_some(p + 1)
}

const fn is_tag_ws(b: u8, allow_newlines: bool) -> bool {
    matches!(b, b' ' | b'\t') || (allow_newlines && matches!(b, b'\n' | b'\r'))
}

const fn is_tag_name_cont(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-'
}

const fn is_attr_name_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || matches!(b, b'_' | b':')
}

const fn is_attr_name_cont(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b':' | b'-')
}

const fn is_unquoted_attr_char(b: u8) -> bool {
    !matches!(
        b,
        b' ' | b'\t' | b'\n' | b'\r' | b'"' | b'\'' | b'=' | b'<' | b'>' | b'`'
    )
}

/// Sorted `CommonMark` 0.31.2 §4.6 Type 6 block-level HTML tag names (lowercase ASCII).
const TYPE6_HTML_TAGS: &[&[u8]] = &[
    b"address",
    b"article",
    b"aside",
    b"base",
    b"basefont",
    b"blockquote",
    b"body",
    b"caption",
    b"center",
    b"col",
    b"colgroup",
    b"dd",
    b"details",
    b"dialog",
    b"dir",
    b"div",
    b"dl",
    b"dt",
    b"fieldset",
    b"figcaption",
    b"figure",
    b"footer",
    b"form",
    b"frame",
    b"frameset",
    b"h1",
    b"h2",
    b"h3",
    b"h4",
    b"h5",
    b"h6",
    b"head",
    b"header",
    b"hr",
    b"html",
    b"iframe",
    b"legend",
    b"li",
    b"link",
    b"main",
    b"menu",
    b"menuitem",
    b"nav",
    b"noframes",
    b"ol",
    b"optgroup",
    b"option",
    b"p",
    b"param",
    b"search",
    b"section",
    b"summary",
    b"table",
    b"tbody",
    b"td",
    b"tfoot",
    b"th",
    b"thead",
    b"title",
    b"tr",
    b"track",
    b"ul",
];

/// Returns `true` when `trimmed` (already stripped of up to 3 leading columns) matches the
/// `CommonMark` 0.31.2 §4.6 Type 6 HTML block start condition: `<` or `</` followed by a
/// case-insensitive Type 6 tag name and space, tab, EOL, `>`, or `/>`.
pub(super) fn is_type6_html_block_open(trimmed: &str) -> bool {
    let bytes = trimmed.as_bytes();
    if bytes.first() != Some(&b'<') {
        return false;
    }
    let name_start = if bytes.get(1) == Some(&b'/') { 2 } else { 1 };
    let mut name_end = name_start;
    while name_end < bytes.len() && bytes[name_end].is_ascii_alphanumeric() {
        name_end += 1;
    }
    let name_len = name_end - name_start;
    if name_len == 0 || name_len > 10 {
        return false;
    }
    let tail = &bytes[name_end..];
    let valid_delim =
        tail.is_empty() || matches!(tail[0], b' ' | b'\t' | b'>') || tail.starts_with(b"/>");
    if !valid_delim {
        return false;
    }
    let mut lower = [0u8; 10];
    for (slot, &b) in lower.iter_mut().zip(&bytes[name_start..name_end]) {
        *slot = b.to_ascii_lowercase();
    }
    TYPE6_HTML_TAGS.binary_search(&&lower[..name_len]).is_ok()
}

/// Strips closed inline MDX JSX comments (`{/* ... */}`) from a single line (e.g. an ATX heading)
/// in strict O(N) time, honoring inline backtick code spans and backslash escapes.
pub(super) fn strip_inline_mdx_comments(input: &str) -> String {
    if !input.contains("{/*") {
        return input.to_owned();
    }
    let bytes = input.as_bytes();
    let Some(last_close_star) = find_last_mdx_close_star(input) else {
        return input.to_owned();
    };
    let mut out = String::with_capacity(input.len());
    let mut pos = 0usize;
    let mut code_ticks = 0usize;
    let mut last_ticks: Option<HashMap<usize, usize>> = None;
    while pos < bytes.len() {
        if code_ticks == 0 && pos + 3 > last_close_star {
            out.push_str(&input[pos..]);
            break;
        }
        if bytes[pos] == b'`' {
            if code_ticks == 0 && is_backslash_escaped(bytes, pos) {
                out.push('`');
                pos += 1;
                continue;
            }
            let run = count_backtick_run(bytes, pos);
            out.push_str(&input[pos..pos + run]);
            let next = pos + run;
            if code_ticks == 0 {
                let map =
                    last_ticks.get_or_insert_with(|| compute_last_backtick_run_positions(bytes));
                if map.get(&run).is_some_and(|&last| last >= next) {
                    code_ticks = run;
                }
            } else if run == code_ticks {
                code_ticks = 0;
            }
            pos = next;
            continue;
        }
        if code_ticks == 0 && bytes[pos..].starts_with(b"{/*") && !is_backslash_escaped(bytes, pos)
        {
            let mut search = pos + 3;
            let mut closed_end = None;
            while search <= last_close_star
                && let Some(rel) = input[search..].find("*/")
            {
                let star = search + rel;
                let mut after = star + 2;
                while after < bytes.len() && matches!(bytes[after], b' ' | b'\t') {
                    after += 1;
                }
                if bytes.get(after) == Some(&b'}') {
                    closed_end = Some(after + 1);
                    break;
                }
                search = star + 2;
            }
            if let Some(end) = closed_end {
                pos = end;
                continue;
            }
        }
        let ch_len = input[pos..].chars().next().map_or(1, char::len_utf8);
        out.push_str(&input[pos..pos + ch_len]);
        pos += ch_len;
    }
    out
}

fn find_last_mdx_close_star(input: &str) -> Option<usize> {
    let bytes = input.as_bytes();
    for (star, _) in input.rmatch_indices("*/") {
        let mut after = star + 2;
        while after < bytes.len() && matches!(bytes[after], b' ' | b'\t') {
            after += 1;
        }
        if bytes.get(after) == Some(&b'}') {
            return Some(star);
        }
    }
    None
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/markdown_text/inline_html.rs"]
mod tests;
