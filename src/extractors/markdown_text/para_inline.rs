use std::collections::HashMap;

use memchr::{memchr, memmem, memrchr};

use super::line_cursor::LineCursor;
use super::lists::ContainerKind;
use super::record_backtick_runs_on_line;

use super::inline_html::{InlineHtmlLineIndex, try_skip_inline_html_tag_multiline};

pub(super) struct ParaLineSlice<'a> {
    pub(super) line_idx: usize,
    pub(super) rest: &'a str,
    pub(super) rel_offset: usize,
}

fn match_containers_for_lookahead<'a>(
    containers: &[ContainerKind],
    raw_line: &'a str,
) -> Option<(LineCursor<'a>, bool, usize)> {
    let mut cursor = LineCursor::from_raw(raw_line);
    let mut matched_all = true;
    let mut last_bq_byte_pos = 0usize;
    for &kind in &containers[1..] {
        if cursor.is_blank() {
            return None;
        }
        match kind {
            ContainerKind::Blockquote => {
                if !cursor.try_strip_bq_marker() {
                    matched_all = false;
                    break;
                }
                last_bq_byte_pos = cursor.byte_pos;
            }
            ContainerKind::ListItem {
                rel_content_col, ..
            } => {
                if cursor.peek_ws_cols() < rel_content_col {
                    matched_all = false;
                    break;
                }
                cursor.consume_ws_cols(rel_content_col);
            }
            ContainerKind::Root => unreachable!(),
        }
    }
    Some((cursor, matched_all, last_bq_byte_pos))
}

pub(super) fn compute_para_closing_runs(
    containers: &[ContainerKind],
    lines: &[&str],
    start_idx: usize,
    first_rest: &str,
) -> Option<std::sync::Arc<HashMap<usize, usize>>> {
    let mut map = HashMap::new();
    record_backtick_runs_on_line(first_rest, start_idx, &mut map);
    for (j, &raw_j) in lines.iter().enumerate().skip(start_idx + 1) {
        let Some((c, matched_all, _)) = match_containers_for_lookahead(containers, raw_j) else {
            break;
        };
        if c.is_blank() || c.is_paragraph_interrupting(matched_all) {
            break;
        }
        if c.rest.contains('`') {
            record_backtick_runs_on_line(c.rest, j, &mut map);
        }
    }
    map.values()
        .any(|&last_line| last_line > start_idx)
        .then(|| std::sync::Arc::new(map))
}

/// Collects a contiguous paragraph chunk starting at `start_idx`, populates suppressed spans for
/// inline HTML / links / link reference definitions, and returns the exclusive end line index.
pub(super) fn scan_para_inline_chunk(
    containers: &[ContainerKind],
    lines: &[&str],
    start_idx: usize,
    first_rest: &str,
    first_rel_offset: usize,
    suppressed_spans: &mut [Vec<(usize, usize)>],
) -> usize {
    let mut chunk = vec![ParaLineSlice {
        line_idx: start_idx,
        rest: first_rest,
        rel_offset: first_rel_offset,
    }];
    let mut end_idx = start_idx;
    for (j, &raw_j) in lines.iter().enumerate().skip(start_idx + 1) {
        let Some((c, matched_all, bq_pos)) = match_containers_for_lookahead(containers, raw_j)
        else {
            break;
        };
        if c.is_blank() || c.is_paragraph_interrupting(matched_all) {
            break;
        }
        chunk.push(ParaLineSlice {
            line_idx: j,
            rest: c.rest,
            rel_offset: c.byte_pos.saturating_sub(bq_pos),
        });
        end_idx = j;
    }
    populate_para_suppressed_spans(&chunk, suppressed_spans);
    end_idx + 1
}

/// Scans a contiguous Markdown paragraph chunk in strictly O(N) time and records sorted,
/// non-overlapping suppressed byte intervals (relative to `bq_content_starts[line_idx]`) for:
/// - `CommonMark` §4.7 link reference definitions (`[ref]: dest "title"`),
/// - `CommonMark` §6.3 inline link/image destinations & titles (`[text](dest "title")`),
/// - `CommonMark` §6.6 multiline inline HTML tags, closing tags, PIs, declarations, and CDATA.
pub(super) fn populate_para_suppressed_spans(
    para_lines: &[ParaLineSlice<'_>],
    suppressed_spans: &mut [Vec<(usize, usize)>],
) {
    if !para_lines.iter().any(|p| p.rest.contains("<!--")) {
        return;
    }
    let total_len: usize = para_lines.iter().map(|p| p.rest.len() + 1).sum();
    let mut buf = String::with_capacity(total_len);
    let mut line_starts = Vec::with_capacity(para_lines.len());
    for (i, slice) in para_lines.iter().enumerate() {
        if i > 0 {
            buf.push('\n');
        }
        line_starts.push(buf.len());
        buf.push_str(slice.rest);
    }

    let ranges = collect_buf_suppressed_ranges(&buf, true);
    if ranges.is_empty() {
        return;
    }
    map_buf_ranges_to_lines(para_lines, &line_starts, &ranges, suppressed_spans);
}

/// Computes sorted, non-overlapping suppressed byte ranges on a single line (such as an ATX
/// heading) for inline HTML constructs and `CommonMark` §6.3 inline link destinations/titles.
pub(super) fn compute_single_line_suppressed_spans(line: &str) -> Vec<(usize, usize)> {
    if !line.contains("<!--") || !line.contains("](") {
        return Vec::new();
    }
    collect_buf_suppressed_ranges(line, false)
}

fn map_buf_ranges_to_lines(
    para_lines: &[ParaLineSlice<'_>],
    line_starts: &[usize],
    ranges: &[(usize, usize)],
    suppressed_spans: &mut [Vec<(usize, usize)>],
) {
    let mut line_i = 0usize;
    for &(span_start, span_end) in ranges {
        while line_i < para_lines.len()
            && line_starts[line_i] + para_lines[line_i].rest.len() <= span_start
        {
            line_i += 1;
        }
        let mut cur = line_i;
        while cur < para_lines.len() {
            let l_start = line_starts[cur];
            if l_start >= span_end {
                break;
            }
            let l_end = l_start + para_lines[cur].rest.len();
            let clip_start = span_start.max(l_start) - l_start;
            let clip_end = span_end.min(l_end) - l_start;
            if clip_start < clip_end {
                let rel = para_lines[cur].rel_offset;
                suppressed_spans[para_lines[cur].line_idx].push((clip_start + rel, clip_end + rel));
            }
            if l_end >= span_end {
                break;
            }
            cur += 1;
        }
    }
}

fn collect_buf_suppressed_ranges(buf: &str, allow_link_ref_defs: bool) -> Vec<(usize, usize)> {
    let bytes = buf.as_bytes();
    let html_idx = InlineHtmlLineIndex::build(bytes);
    let last_rparen = memrchr(b')', bytes);
    let last_comment_close = memmem::rfind(bytes, b"-->");
    let mut backtick_runs: Option<HashMap<usize, usize>> = None;
    let mut spans = Vec::new();
    let mut pos = 0usize;
    let mut at_block_start = allow_link_ref_defs;
    let mut bracket_depth = 0usize;

    while pos < bytes.len() {
        if at_block_start && (pos == 0 || bytes[pos - 1] == b'\n') {
            if let Some(def_end) = try_parse_link_ref_def(bytes, pos, &html_idx, last_rparen) {
                spans.push((pos, def_end));
                pos = def_end;
                bracket_depth = 0;
                continue;
            }
            at_block_start = false;
        }

        match bytes[pos] {
            b'\\' => {
                pos += if bytes.get(pos + 1).is_some_and(u8::is_ascii_punctuation) {
                    2
                } else {
                    1
                };
            }
            b'\n' => pos += 1,
            b'`' => {
                pos = skip_backtick_span_in_buf(bytes, pos, &mut backtick_runs);
            }
            b'<' => {
                pos = step_lt_in_buf(bytes, pos, &html_idx, last_comment_close, &mut spans);
            }
            b'[' => {
                bracket_depth = bracket_depth.saturating_add(1);
                pos += 1;
            }
            b']' => {
                if bracket_depth > 0 {
                    bracket_depth -= 1;
                    if bytes.get(pos + 1) == Some(&b'(')
                        && let Some(close_end) =
                            try_parse_inline_link_tail(bytes, pos + 1, &html_idx, last_rparen)
                    {
                        spans.push((pos + 1, close_end));
                        pos = close_end;
                        continue;
                    }
                }
                pos += 1;
            }
            _ => {
                let rel = bytes[pos + 1..]
                    .iter()
                    .position(|&b| matches!(b, b'\\' | b'`' | b'<' | b'[' | b']' | b'\n'))
                    .map_or(bytes.len() - pos, |r| r + 1);
                pos += rel;
            }
        }
    }

    spans
}

fn step_lt_in_buf(
    bytes: &[u8],
    pos: usize,
    html_idx: &InlineHtmlLineIndex,
    last_comment_close: Option<usize>,
    spans: &mut Vec<(usize, usize)>,
) -> usize {
    if bytes[pos..].starts_with(b"<!--") {
        if bytes[pos..].starts_with(b"<!-->") {
            return pos + 5;
        }
        if bytes[pos..].starts_with(b"<!--->") {
            return pos + 6;
        }
        if last_comment_close.is_some_and(|c| c >= pos + 4)
            && let Some(rel) = memmem::find(&bytes[pos + 4..], b"-->")
        {
            return pos + 4 + rel + 3;
        }
        return pos + 1;
    }
    if let Some(tag_end) = try_skip_inline_html_tag_multiline(bytes, pos, html_idx) {
        spans.push((pos, tag_end));
        tag_end
    } else {
        pos + 1
    }
}

fn skip_backtick_span_in_buf(
    bytes: &[u8],
    pos: usize,
    backtick_runs: &mut Option<HashMap<usize, usize>>,
) -> usize {
    let run = bytes[pos..].iter().take_while(|&&b| b == b'`').count();
    let map = backtick_runs.get_or_insert_with(|| build_last_backtick_positions(bytes));
    let search_start = pos + run;
    if map.get(&run).is_none_or(|&last| last < search_start) {
        return search_start;
    }
    let mut scan = search_start;
    while let Some(rel) = memchr(b'`', &bytes[scan..]) {
        let hit = scan + rel;
        let hit_run = bytes[hit..].iter().take_while(|&&b| b == b'`').count();
        if hit_run == run {
            return hit + hit_run;
        }
        scan = hit + hit_run;
    }
    search_start
}

fn build_last_backtick_positions(bytes: &[u8]) -> HashMap<usize, usize> {
    let mut map = HashMap::new();
    let mut i = 0usize;
    while let Some(rel) = memchr(b'`', &bytes[i..]) {
        let start = i + rel;
        let run = bytes[start..].iter().take_while(|&&b| b == b'`').count();
        map.insert(run, start);
        i = start + run;
    }
    map
}

fn try_parse_link_ref_def(
    bytes: &[u8],
    line_start: usize,
    html_idx: &InlineHtmlLineIndex,
    last_rparen: Option<usize>,
) -> Option<usize> {
    let mut p = line_start;
    let mut spaces = 0usize;
    while p < bytes.len() && bytes[p] == b' ' && spaces < 3 {
        p += 1;
        spaces += 1;
    }
    if bytes.get(p) != Some(&b'[') {
        return None;
    }
    p = parse_link_label(bytes, p)?;
    if bytes.get(p) != Some(&b':') {
        return None;
    }
    p += 1;
    p = skip_opt_ws_one_nl(bytes, p).0;
    p = parse_link_destination(bytes, p)?;
    let eol_after_dest = rest_of_line_is_blank(bytes, p);
    let (after_ws, saw_nl) = skip_opt_ws_one_nl(bytes, p);
    if after_ws > p
        && let Some(title_end) = parse_link_title(bytes, after_ws, html_idx, last_rparen)
        && let Some(next_line) = rest_of_line_is_blank(bytes, title_end)
    {
        return Some(next_line);
    }
    if !saw_nl && eol_after_dest.is_none() {
        return None;
    }
    eol_after_dest
}

fn parse_link_label(bytes: &[u8], open_bracket: usize) -> Option<usize> {
    const MAX_LABEL_BYTES: usize = 999;
    let mut p = open_bracket + 1;
    let limit = (p + MAX_LABEL_BYTES).min(bytes.len());
    let mut saw_non_ws = false;
    while p < limit {
        match bytes[p] {
            b'\\' if p + 1 < limit && bytes[p + 1].is_ascii_punctuation() => {
                saw_non_ws = true;
                p += 2;
            }
            b'[' => return None,
            b']' => return saw_non_ws.then_some(p + 1),
            b => {
                if !matches!(b, b' ' | b'\t' | b'\n' | b'\r') {
                    saw_non_ws = true;
                }
                p += 1;
            }
        }
    }
    None
}

fn try_parse_inline_link_tail(
    bytes: &[u8],
    open_paren: usize,
    html_idx: &InlineHtmlLineIndex,
    last_rparen: Option<usize>,
) -> Option<usize> {
    if last_rparen.is_none_or(|l| l <= open_paren) {
        return None;
    }
    let mut p = skip_ws(bytes, open_paren + 1);
    if bytes.get(p) == Some(&b')') {
        return Some(p + 1);
    }
    p = parse_link_destination(bytes, p)?;
    let after_dest = p;
    p = skip_ws(bytes, p);
    if bytes.get(p) == Some(&b')') {
        return Some(p + 1);
    }
    if p == after_dest {
        return None;
    }
    p = parse_link_title(bytes, p, html_idx, last_rparen)?;
    p = skip_ws(bytes, p);
    (bytes.get(p) == Some(&b')')).then_some(p + 1)
}

fn parse_link_destination(bytes: &[u8], start: usize) -> Option<usize> {
    if bytes.get(start) == Some(&b'<') {
        let mut p = start + 1;
        while p < bytes.len() {
            match bytes[p] {
                b'>' => return Some(p + 1),
                b'<' | b'\n' | b'\r' => return None,
                b'\\' if bytes.get(p + 1).is_some_and(u8::is_ascii_punctuation) => p += 2,
                _ => p += 1,
            }
        }
        return None;
    }
    let mut p = start;
    let mut paren_depth = 0usize;
    while p < bytes.len() {
        match bytes[p] {
            b'\\' if bytes.get(p + 1).is_some_and(u8::is_ascii_punctuation) => p += 2,
            b'(' => {
                if paren_depth >= 32 {
                    return None;
                }
                paren_depth += 1;
                p += 1;
            }
            b')' => {
                if paren_depth == 0 {
                    break;
                }
                paren_depth -= 1;
                p += 1;
            }
            b if b <= 0x20 || b == 0x7f => break,
            _ => p += 1,
        }
    }
    (p > start && paren_depth == 0).then_some(p)
}

fn parse_link_title(
    bytes: &[u8],
    start: usize,
    html_idx: &InlineHtmlLineIndex,
    last_rparen: Option<usize>,
) -> Option<usize> {
    let (close, forbid_open, last_close) = match bytes.get(start).copied()? {
        b'"' => (b'"', None, html_idx.dq),
        b'\'' => (b'\'', None, html_idx.sq),
        b'(' => (b')', Some(b'('), last_rparen),
        _ => return None,
    };
    if last_close.is_none_or(|l| l <= start) {
        return None;
    }
    let mut p = start + 1;
    while p < bytes.len() {
        let b = bytes[p];
        if b == b'\\' && bytes.get(p + 1).is_some_and(u8::is_ascii_punctuation) {
            p += 2;
            continue;
        }
        if b == close {
            return Some(p + 1);
        }
        if forbid_open == Some(b) {
            return None;
        }
        p += 1;
    }
    None
}

fn skip_ws(bytes: &[u8], mut p: usize) -> usize {
    while p < bytes.len() && matches!(bytes[p], b' ' | b'\t' | b'\n' | b'\r') {
        p += 1;
    }
    p
}

fn skip_opt_ws_one_nl(bytes: &[u8], mut p: usize) -> (usize, bool) {
    while p < bytes.len() && matches!(bytes[p], b' ' | b'\t') {
        p += 1;
    }
    let mut saw_nl = false;
    if bytes.get(p) == Some(&b'\n') {
        saw_nl = true;
        p += 1;
        while p < bytes.len() && matches!(bytes[p], b' ' | b'\t') {
            p += 1;
        }
    }
    (p, saw_nl)
}

fn rest_of_line_is_blank(bytes: &[u8], mut p: usize) -> Option<usize> {
    while p < bytes.len() && matches!(bytes[p], b' ' | b'\t' | b'\r') {
        p += 1;
    }
    if p == bytes.len() {
        Some(p)
    } else if bytes[p] == b'\n' {
        Some(p + 1)
    } else {
        None
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/markdown_text/para_inline.rs"]
mod tests;
