use memchr::memchr;

use super::inline_html::is_type6_html_block_open;

#[derive(Clone, Copy)]
pub(super) struct ListMarkerInfo<'a> {
    pub(super) rel_content_col: usize,
    pub(super) consumed_bytes: usize,
    pub(super) after_raw_col: usize,
    pub(super) after_virtual_spaces: usize,
    pub(super) after_marker: &'a str,
    pub(super) starts_indented_code: bool,
    pub(super) is_empty: bool,
    pub(super) ordered_num: Option<u32>,
}

#[derive(Clone, Copy)]
pub(super) struct LineCursor<'a> {
    pub(super) virtual_spaces: usize,
    pub(super) raw_col: usize,
    pub(super) byte_pos: usize,
    pub(super) rest: &'a str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum HtmlBlockKind {
    Type1,
    Type3Pi,
    Type4Decl,
    Type5Cdata,
    Type6,
}

const fn advance_indent_col(cols: usize, b: u8) -> Option<usize> {
    match b {
        b' ' => Some(cols + 1),
        b'\t' => Some(cols + (4 - (cols % 4))),
        _ => None,
    }
}

impl<'a> LineCursor<'a> {
    pub(super) const fn from_raw(line: &'a str) -> Self {
        Self {
            virtual_spaces: 0,
            raw_col: 0,
            byte_pos: 0,
            rest: line,
        }
    }

    pub(super) fn is_blank(self) -> bool {
        self.rest.trim().is_empty()
    }

    pub(super) fn leading_indent_info(self) -> (usize, usize, usize) {
        let mut cols = self.virtual_spaces;
        let mut raw_col = self.raw_col;
        let mut byte_idx = 0usize;
        for (idx, b) in self.rest.bytes().enumerate() {
            let Some(next) = advance_indent_col(raw_col, b) else {
                break;
            };
            cols += next - raw_col;
            raw_col = next;
            byte_idx = idx + 1;
        }
        (cols, byte_idx, raw_col)
    }

    pub(super) fn peek_ws_cols(self) -> usize {
        self.leading_indent_info().0
    }

    pub(super) fn consume_ws_cols(&mut self, mut needed: usize) {
        if needed <= self.virtual_spaces {
            self.virtual_spaces -= needed;
            return;
        }
        needed -= self.virtual_spaces;
        self.virtual_spaces = 0;
        let bytes = self.rest.as_bytes();
        let mut idx = 0usize;
        while needed > 0 && idx < bytes.len() {
            let Some(next_rc) = advance_indent_col(self.raw_col, bytes[idx]) else {
                break;
            };
            let width = next_rc - self.raw_col;
            self.raw_col = next_rc;
            idx += 1;
            if width > needed {
                self.virtual_spaces = width - needed;
                needed = 0;
            } else {
                needed -= width;
            }
        }
        self.byte_pos += idx;
        self.rest = &self.rest[idx..];
    }

    pub(super) fn starts_bq_marker(self) -> bool {
        let (indent, idx, _) = self.leading_indent_info();
        indent <= 3 && self.rest.as_bytes().get(idx) == Some(&b'>')
    }

    pub(super) fn try_strip_bq_marker(&mut self) -> bool {
        let (indent, mut idx, mut col) = self.leading_indent_info();
        let bytes = self.rest.as_bytes();
        if indent > 3 || bytes.get(idx) != Some(&b'>') {
            return false;
        }
        idx += 1;
        col += 1;
        let mut new_virtual_spaces = 0usize;
        if let Some(&next_b) = bytes.get(idx) {
            if next_b == b' ' {
                idx += 1;
                col += 1;
            } else if next_b == b'\t' {
                let tab_end = col + (4 - (col % 4));
                new_virtual_spaces = tab_end - (col + 1);
                col = tab_end;
                idx += 1;
            }
        }
        self.byte_pos += idx;
        self.rest = &self.rest[idx..];
        self.raw_col = col;
        self.virtual_spaces = new_virtual_spaces;
        true
    }

    pub(super) fn strip_up_to_indent(self, max_indent: usize) -> Option<&'a str> {
        let (ws_cols, byte_idx, _) = self.leading_indent_info();
        (ws_cols <= max_indent).then_some(&self.rest[byte_idx..])
    }

    pub(super) fn parse_opening_fence(self, max_indent: usize) -> Option<(char, usize)> {
        let rest = self.strip_up_to_indent(max_indent)?;
        parse_opening_fence_body(rest)
    }

    pub(super) fn is_closing_fence(
        self,
        fence_ch: char,
        min_len: usize,
        max_indent: usize,
    ) -> bool {
        let Some(rest) = self.strip_up_to_indent(max_indent) else {
            return false;
        };
        let count = rest.chars().take_while(|&c| c == fence_ch).count();
        count >= min_len && rest[count..].trim().is_empty()
    }

    pub(super) fn is_thematic_break(self, max_indent: usize) -> bool {
        self.strip_up_to_indent(max_indent)
            .is_some_and(is_thematic_break_body)
    }

    pub(super) fn is_setext_underline(self, max_indent: usize) -> bool {
        self.strip_up_to_indent(max_indent)
            .is_some_and(is_setext_underline_body)
    }

    pub(super) fn parse_atx_heading(self, max_indent: usize) -> Option<(usize, &'a str)> {
        let trimmed = self.strip_up_to_indent(max_indent)?;
        parse_atx_heading_body(trimmed)
    }

    /// Parses `CommonMark` §4.6 HTML block openers of types 1, 3, 4, and 5 at indent <= `max_indent`,
    /// returning `(kind, slice_to_check_for_same_line_close)`.
    pub(super) fn parse_html_block_open(
        self,
        max_indent: usize,
    ) -> Option<(HtmlBlockKind, &'a str)> {
        let trimmed = self.strip_up_to_indent(max_indent)?;
        let bytes = trimmed.as_bytes();
        if bytes.first() != Some(&b'<') {
            return None;
        }
        if bytes.starts_with(b"<?") {
            return Some((HtmlBlockKind::Type3Pi, trimmed));
        }
        if bytes.starts_with(b"<![CDATA[") {
            return Some((HtmlBlockKind::Type5Cdata, &trimmed[9..]));
        }
        if bytes.get(1) == Some(&b'!') && bytes.get(2).is_some_and(u8::is_ascii_alphabetic) {
            return Some((HtmlBlockKind::Type4Decl, &trimmed[3..]));
        }
        parse_type1_html_open_body(trimmed).map(|after_open| (HtmlBlockKind::Type1, after_open))
    }

    pub(super) fn is_type6_html_block_open(self, max_indent: usize) -> bool {
        self.strip_up_to_indent(max_indent)
            .is_some_and(is_type6_html_block_open)
    }

    /// `CommonMark` §4.6 HTML block openers (types 1–6) that can interrupt a paragraph.
    pub(super) fn is_html_block_open_1_to_6(self, max_indent: usize) -> bool {
        self.strip_up_to_indent(max_indent)
            .is_some_and(|trimmed| trimmed.starts_with("<!--") || is_type6_html_block_open(trimmed))
            || self.parse_html_block_open(max_indent).is_some()
    }

    pub(super) fn is_paragraph_interrupting(self, allow_setext: bool) -> bool {
        if self.peek_ws_cols() > 3 {
            return false;
        }
        self.starts_bq_marker()
            || self.parse_opening_fence(3).is_some()
            || (allow_setext && self.is_setext_underline(3))
            || self.is_thematic_break(3)
            || self.parse_atx_heading(3).is_some()
            || self.is_html_block_open_1_to_6(3)
            || self
                .strip_list_marker()
                .is_some_and(|m| !m.is_empty && m.ordered_num.is_none_or(|n| n == 1))
    }

    pub(super) fn strip_list_marker(self) -> Option<ListMarkerInfo<'a>> {
        let (indent, ws_end_idx, ws_end_raw_col) = self.leading_indent_info();
        let trimmed = &self.rest[ws_end_idx..];
        if is_thematic_break_body(trimmed) {
            return None;
        }
        let (marker_len, ordered_num) = parse_list_marker_len(trimmed)?;
        let after_marker_col = indent + marker_len;
        let marker_raw_end_col = ws_end_raw_col + marker_len;
        let rest = &trimmed[marker_len..];
        if rest.is_empty() {
            return Some(ListMarkerInfo {
                rel_content_col: after_marker_col + 1,
                consumed_bytes: ws_end_idx + marker_len,
                after_raw_col: marker_raw_end_col,
                after_virtual_spaces: 0,
                after_marker: "",
                starts_indented_code: false,
                is_empty: true,
                ordered_num,
            });
        }
        let mut col = after_marker_col;
        let mut raw_c = marker_raw_end_col;
        let mut ws_bytes = 0usize;
        for b in rest.bytes() {
            let Some(next_raw) = advance_indent_col(raw_c, b) else {
                break;
            };
            col += next_raw - raw_c;
            raw_c = next_raw;
            ws_bytes += 1;
        }
        if ws_bytes == 0 {
            return None;
        }
        let tail = &rest[ws_bytes..];
        if tail.is_empty() {
            return Some(ListMarkerInfo {
                rel_content_col: after_marker_col + 1,
                consumed_bytes: ws_end_idx + marker_len + ws_bytes,
                after_raw_col: raw_c,
                after_virtual_spaces: 0,
                after_marker: "",
                starts_indented_code: false,
                is_empty: true,
                ordered_num,
            });
        }
        let starts_indented_code = col - after_marker_col >= 5;
        let rel_content_col = if starts_indented_code {
            after_marker_col + 1
        } else {
            col
        };
        Some(ListMarkerInfo {
            rel_content_col,
            consumed_bytes: ws_end_idx + marker_len + ws_bytes,
            after_raw_col: raw_c,
            after_virtual_spaces: 0,
            after_marker: tail,
            starts_indented_code,
            is_empty: false,
            ordered_num,
        })
    }

    pub(super) fn advance_list_marker(&mut self, marker: &ListMarkerInfo<'a>) {
        self.byte_pos += marker.consumed_bytes;
        self.rest = marker.after_marker;
        self.raw_col = marker.after_raw_col;
        self.virtual_spaces = marker.after_virtual_spaces;
    }
}

fn parse_opening_fence_body(rest: &str) -> Option<(char, usize)> {
    let first = rest.chars().next()?;
    if first != '`' && first != '~' {
        return None;
    }
    let count = rest.chars().take_while(|&c| c == first).count();
    if count < 3 {
        return None;
    }
    // Backtick info strings cannot contain backticks (CommonMark spec).
    if first == '`' && rest[count..].contains('`') {
        return None;
    }
    Some((first, count))
}

fn is_thematic_break_body(trimmed: &str) -> bool {
    let bytes = trimmed.as_bytes();
    let Some(&marker) = bytes.first() else {
        return false;
    };
    if !matches!(marker, b'-' | b'_' | b'*') {
        return false;
    }
    let mut count = 0usize;
    for &b in bytes {
        if b == marker {
            count += 1;
        } else if b != b' ' && b != b'\t' {
            return false;
        }
    }
    count >= 3
}

fn is_setext_underline_body(trimmed: &str) -> bool {
    let t = trimmed.trim_end_matches([' ', '\t']);
    !t.is_empty() && (t.bytes().all(|b| b == b'=') || t.bytes().all(|b| b == b'-'))
}

fn parse_type1_html_open_body(trimmed: &str) -> Option<&str> {
    let bytes = trimmed.as_bytes();
    if bytes.first() != Some(&b'<') {
        return None;
    }
    let after_lt = &bytes[1..];
    for &name in &[&b"script"[..], b"pre", b"style", b"textarea"] {
        if after_lt.len() >= name.len()
            && after_lt[..name.len()].eq_ignore_ascii_case(name)
            && after_lt
                .get(name.len())
                .is_none_or(|&b| matches!(b, b' ' | b'\t' | b'>'))
        {
            return Some(&trimmed[1 + name.len()..]);
        }
    }
    None
}

pub(super) fn line_closes_html_block(line: &str, kind: HtmlBlockKind) -> bool {
    match kind {
        HtmlBlockKind::Type1 => line_contains_closing_type1_tag(line),
        HtmlBlockKind::Type3Pi => line.contains("?>"),
        HtmlBlockKind::Type4Decl => line.contains('>'),
        HtmlBlockKind::Type5Cdata => line.contains("]]>"),
        HtmlBlockKind::Type6 => false,
    }
}

/// `CommonMark` §4.6 Type 1 end condition: ANY of `</script>`, `</pre>`, `</style>`, `</textarea>`
/// (case-insensitive) closes ANY open Type 1 HTML block regardless of which tag opened it.
pub(super) fn line_contains_closing_type1_tag(line: &str) -> bool {
    const CLOSERS: &[&[u8]] = &[b"</script>", b"</pre>", b"</style>", b"</textarea>"];
    let bytes = line.as_bytes();
    let mut pos = 0usize;
    while let Some(rel) = memchr(b'<', &bytes[pos..]) {
        let hit = pos + rel;
        let tail = &bytes[hit..];
        if CLOSERS.iter().any(|needle| {
            tail.len() >= needle.len() && tail[..needle.len()].eq_ignore_ascii_case(needle)
        }) {
            return true;
        }
        pos = hit + 1;
    }
    false
}

fn parse_list_marker_len(trimmed: &str) -> Option<(usize, Option<u32>)> {
    if trimmed.starts_with(['-', '*', '+']) {
        return Some((1, None));
    }
    let digits = trimmed.bytes().take_while(u8::is_ascii_digit).count();
    if digits > 0
        && digits <= 9
        && trimmed
            .as_bytes()
            .get(digits)
            .is_some_and(|&b| b == b'.' || b == b')')
    {
        let num = trimmed[..digits].parse::<u32>().ok();
        Some((digits + 1, num))
    } else {
        None
    }
}

pub(crate) fn parse_markdown_list_marker_col(line: &str) -> Option<usize> {
    LineCursor::from_raw(line)
        .strip_list_marker()
        .map(|info| info.rel_content_col)
}

pub(crate) fn parse_atx_heading(line: &str) -> Option<(usize, &str)> {
    LineCursor::from_raw(line).parse_atx_heading(3)
}

fn parse_atx_heading_body(trimmed: &str) -> Option<(usize, &str)> {
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    if hashes == 0 || hashes > 6 {
        return None;
    }
    let rest = &trimmed[hashes..];
    if rest.is_empty() {
        return Some((hashes, ""));
    }
    let first = rest.as_bytes()[0];
    if first != b' ' && first != b'\t' {
        return None;
    }
    Some((hashes, rest.trim()))
}

pub(super) fn detect_yaml_frontmatter_end(lines: &[&str]) -> Option<usize> {
    let first = lines.first()?.strip_prefix('\u{FEFF}').unwrap_or(lines[0]);
    if first.trim_end() != "---" {
        return None;
    }
    lines
        .iter()
        .enumerate()
        .skip(1)
        .find(|(_, l)| matches!(l.trim_end(), "---" | "..."))
        .map(|(idx, _)| idx)
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/markdown_text/line_cursor.rs"]
mod tests;
