mod headings;
mod html_scan;
mod inline_html;
mod line_cursor;
mod lists;
mod para_inline;

use std::collections::HashMap;

use crate::errors::ClaimLockError;
use crate::extractors::make_evidence_self;
use crate::models::{EvidenceResult, SliceKind};

pub(crate) use self::headings::MarkdownCachedFile;
#[cfg(test)]
use self::headings::{collect_markdown_headings, extract_from_markdown};
pub(crate) use self::html_scan::HtmlLexState;
use self::inline_html::{InlineHtmlLineIndex, strip_inline_mdx_comments, try_skip_inline_html_tag};
pub(crate) use self::line_cursor::{parse_atx_heading, parse_markdown_list_marker_col};
pub(crate) use self::lists::{MarkdownLineMask, scan_markdown_line_mask};
use self::para_inline::compute_single_line_suppressed_spans;

pub(crate) fn validate_markdown_slice(
    slice_kind: SliceKind,
    target_label: &str,
) -> Result<(), ClaimLockError> {
    if !matches!(slice_kind, SliceKind::Exists | SliceKind::Body) {
        return Err(ClaimLockError::unsupported_slice(
            target_label,
            format!("slice '{slice_kind}' is not supported for Markdown files"),
        ));
    }
    Ok(())
}

pub(crate) fn validate_text_fallback_request(
    rel_path: &str,
    selector: Option<&str>,
    slice_kind: SliceKind,
    target_label: &str,
) -> Result<(), ClaimLockError> {
    if !matches!(slice_kind, SliceKind::Exists | SliceKind::Body) {
        return Err(ClaimLockError::unsupported_slice(
            target_label,
            format!("slice '{slice_kind}' is not supported for generic text files"),
        ));
    }
    if let Some(sel) = selector {
        return Err(ClaimLockError::broken_target(
            target_label,
            format!("selector '#{sel}' is not supported for generic text file '{rel_path}'"),
        ));
    }
    Ok(())
}

pub(crate) fn extract_from_text(content: &str) -> EvidenceResult {
    let normalized = normalize_plain_text(content);
    make_evidence_self(normalized)
}

pub(super) fn normalize_plain_text(text: &str) -> String {
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    let mut out = Vec::new();
    let mut prev_blank = false;
    for raw_line in text.split('\n') {
        let trimmed = raw_line.trim_end();
        if trimmed.is_empty() {
            if !out.is_empty() && !prev_blank {
                out.push("");
            }
            prev_blank = true;
        } else {
            out.push(trimmed);
            prev_blank = false;
        }
    }
    while out.last().is_some_and(|l| l.is_empty()) {
        out.pop();
    }
    out.join("\n")
}

pub(crate) fn parse_markdown_selector(selector: &str) -> Option<Vec<String>> {
    let segments: Vec<String> = selector.trim().split('/').map(github_slug).collect();
    if segments.iter().any(String::is_empty) {
        return None;
    }
    Some(segments)
}

pub(crate) fn github_slug(heading: &str) -> String {
    let mut no_comments = String::with_capacity(heading.len());
    scan_inline_html_comments_on_line(
        heading,
        true,
        |outside| no_comments.push_str(outside),
        |_| {},
    );
    let no_comments = strip_inline_mdx_comments(&no_comments);
    let cleaned = strip_markdown_links(no_comments.trim().trim_end_matches('#').trim());
    let mut slug = String::new();
    for ch in cleaned.chars() {
        if ch.is_alphanumeric() {
            for lc in ch.to_lowercase() {
                slug.push(lc);
            }
        } else if ch == ' ' || ch == '-' || ch == '_' {
            slug.push(if ch == ' ' { '-' } else { ch });
        }
    }
    slug
}

/// Strips Markdown link destinations (`[label](url)` and `[label][ref]`) iteratively in O(N)
/// time and O(1) call-stack depth so adversarial nested brackets cannot stack-overflow or blow up.
fn strip_markdown_links(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    let n = chars.len();
    if n == 0 {
        return String::new();
    }

    let mut bracket_match: Vec<Option<usize>> = vec![None; n];
    let mut paren_match: Vec<Option<usize>> = vec![None; n];
    let mut is_unescaped_rbracket: Vec<bool> = vec![false; n];
    let mut bracket_stack: Vec<usize> = Vec::new();
    let mut paren_stack: Vec<usize> = Vec::new();

    let mut i = 0;
    while i < n {
        match chars[i] {
            '\\' if i + 1 < n => {
                i += 2;
                continue;
            }
            '[' => bracket_stack.push(i),
            ']' => {
                is_unescaped_rbracket[i] = true;
                if let Some(open) = bracket_stack.pop() {
                    bracket_match[open] = Some(i);
                }
            }
            '(' => paren_stack.push(i),
            ')' => {
                if let Some(open) = paren_stack.pop() {
                    paren_match[open] = Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }

    let mut next_rbracket: Vec<Option<usize>> = vec![None; n];
    let mut last_rb: Option<usize> = None;
    for idx in (0..n).rev() {
        if is_unescaped_rbracket[idx] {
            last_rb = Some(idx);
        }
        next_rbracket[idx] = last_rb;
    }

    let mut skip_to: Vec<usize> = vec![0; n];
    let mut out = String::with_capacity(input.len());
    let mut pos = 0;
    while pos < n {
        if skip_to[pos] != 0 {
            pos = skip_to[pos];
            continue;
        }
        if chars[pos] == '\\' && pos + 1 < n {
            out.push('\\');
            out.push(chars[pos + 1]);
            pos += 2;
            continue;
        }
        if chars[pos] == '['
            && let Some(close_b) = bracket_match[pos]
        {
            let dest_after = match chars.get(close_b + 1) {
                Some(&'(') => paren_match[close_b + 1].map(|close_p| close_p + 1),
                Some(&'[') if close_b + 2 < n => {
                    next_rbracket[close_b + 2].map(|close_r| close_r + 1)
                }
                _ => None,
            };
            if let Some(after) = dest_after {
                skip_to[close_b] = after;
                pos += 1;
                continue;
            }
        }
        out.push(chars[pos]);
        pos += 1;
    }

    out
}

pub(super) fn count_backtick_run(bytes: &[u8], start: usize) -> usize {
    bytes[start..].iter().take_while(|&&b| b == b'`').count()
}

pub(super) fn is_backslash_escaped(bytes: &[u8], idx: usize) -> bool {
    let mut backslashes = 0usize;
    let mut cur = idx;
    while cur > 0 && bytes[cur - 1] == b'\\' {
        backslashes += 1;
        cur -= 1;
    }
    backslashes % 2 == 1
}

pub(super) fn compute_last_backtick_run_positions(bytes: &[u8]) -> HashMap<usize, usize> {
    let mut last_pos = HashMap::new();
    let mut i = 0usize;
    while let Some(rel) = memchr::memchr(b'`', &bytes[i..]) {
        let start = i + rel;
        let run = count_backtick_run(bytes, start);
        last_pos.insert(run, start);
        i = start + run;
    }
    last_pos
}

pub(super) fn record_backtick_runs_on_line(
    line: &str,
    line_idx: usize,
    out: &mut HashMap<usize, usize>,
) {
    let bytes = line.as_bytes();
    let mut i = 0usize;
    while let Some(rel) = memchr::memchr(b'`', &bytes[i..]) {
        let start = i + rel;
        let run = count_backtick_run(bytes, start);
        out.insert(run, line_idx);
        i = start + run;
    }
}

struct CommentScanMode<'a> {
    line_idx: usize,
    respect_inline_code: bool,
    allow_unclosed: bool,
    code_ticks: &'a mut usize,
    para_closing_runs: Option<&'a HashMap<usize, usize>>,
    suppressed_spans: &'a [(usize, usize)],
    suppressed_offset: usize,
}

/// Scans a single line for HTML comments (`<!-- ... -->`), updating `in_html_comment` across lines.
/// When `respect_inline_code` is true, `CommonMark` backtick code spans suppress `<!--` openings in
/// O(N) time by precomputing the last start position of each backtick run length on the line.
/// Returns `true` if any part of the line was inside an HTML comment.
#[cfg(test)]
pub(crate) fn scan_html_comments_on_line(
    line: &str,
    respect_inline_code: bool,
    in_html_comment: &mut bool,
    on_outside: impl FnMut(&str),
    mut on_comment: impl FnMut(&str),
) -> bool {
    let mut code_ticks = 0usize;
    let mut mode = CommentScanMode {
        line_idx: 0,
        respect_inline_code,
        allow_unclosed: true,
        code_ticks: &mut code_ticks,
        para_closing_runs: None,
        suppressed_spans: &[],
        suppressed_offset: 0,
    };
    scan_html_comments_on_line_with_mode(line, in_html_comment, &mut mode, on_outside, |seg, _| {
        on_comment(seg);
    })
}

pub(crate) struct ParaCommentScan<'a> {
    pub(crate) line_idx: usize,
    pub(crate) respect_inline_code: bool,
    pub(crate) in_html_comment: &'a mut bool,
    pub(crate) code_ticks: &'a mut usize,
    pub(crate) para_closing_runs: Option<&'a HashMap<usize, usize>>,
    pub(crate) suppressed_spans: &'a [(usize, usize)],
    pub(crate) suppressed_offset: usize,
}

/// Paragraph-aware variant of [`scan_html_comments_on_line`] that carries active inline backtick
/// code span state (`code_ticks`) across consecutive non-blank paragraph lines.
pub(crate) fn scan_html_comments_on_line_with_para(
    line: &str,
    scan: &mut ParaCommentScan<'_>,
    on_outside: impl FnMut(&str),
    mut on_comment: impl FnMut(&str),
) -> bool {
    scan_html_comments_on_line_with_para_segments(line, scan, on_outside, |seg, _| {
        on_comment(seg);
    })
}

/// Variant of [`scan_html_comments_on_line_with_para`] that notifies `on_comment(segment, is_closed)`
/// so callers can distinguish closed comments from a trailing unclosed inline `<!--` segment.
pub(crate) fn scan_html_comments_on_line_with_para_segments(
    line: &str,
    scan: &mut ParaCommentScan<'_>,
    on_outside: impl FnMut(&str),
    on_comment: impl FnMut(&str, bool),
) -> bool {
    let mut mode = CommentScanMode {
        line_idx: scan.line_idx,
        respect_inline_code: scan.respect_inline_code,
        allow_unclosed: true,
        code_ticks: scan.code_ticks,
        para_closing_runs: scan.para_closing_runs,
        suppressed_spans: scan.suppressed_spans,
        suppressed_offset: scan.suppressed_offset,
    };
    scan_html_comments_on_line_with_mode(
        line,
        scan.in_html_comment,
        &mut mode,
        on_outside,
        on_comment,
    )
}

/// Scans closed inline HTML comments (`<!-- ... -->`) on a single-line leaf block such as a
/// `CommonMark` ATX heading, treating any unclosed trailing `<!--` as literal outside text.
pub(crate) fn scan_inline_html_comments_on_line(
    line: &str,
    respect_inline_code: bool,
    on_outside: impl FnMut(&str),
    mut on_comment: impl FnMut(&str),
) -> bool {
    let mut in_html_comment = false;
    let mut code_ticks = 0usize;
    let single_spans = if respect_inline_code {
        compute_single_line_suppressed_spans(line)
    } else {
        Vec::new()
    };
    let mut mode = CommentScanMode {
        line_idx: 0,
        respect_inline_code,
        allow_unclosed: false,
        code_ticks: &mut code_ticks,
        para_closing_runs: None,
        suppressed_spans: &single_spans,
        suppressed_offset: 0,
    };
    scan_html_comments_on_line_with_mode(
        line,
        &mut in_html_comment,
        &mut mode,
        on_outside,
        |seg, _| {
            on_comment(seg);
        },
    )
}

fn abrupt_html_comment_len(bytes_from_open: &[u8]) -> Option<usize> {
    if bytes_from_open.starts_with(b"<!-->") {
        Some(5)
    } else if bytes_from_open.starts_with(b"<!--->") {
        Some(6)
    } else {
        None
    }
}

struct CommentScanCtx<'a, F1, F2> {
    allow_unclosed: bool,
    last_close: Option<usize>,
    in_html_comment: &'a mut bool,
    saw_comment: bool,
    on_outside: F1,
    on_comment: F2,
}

impl<F1, F2> CommentScanCtx<'_, F1, F2>
where
    F1: FnMut(&str),
    F2: FnMut(&str, bool),
{
    fn consume_open_comment(&mut self, line: &str, pos: usize, hit: usize) -> Option<usize> {
        if let Some(abrupt_len) = abrupt_html_comment_len(&line.as_bytes()[hit..]) {
            if hit > pos {
                (self.on_outside)(&line[pos..hit]);
            }
            (self.on_comment)("", true);
            self.saw_comment = true;
            return Some(hit + abrupt_len);
        }
        if !self.allow_unclosed && self.last_close.is_none_or(|c| c < hit + 4) {
            (self.on_outside)(&line[pos..]);
            return None;
        }
        if hit > pos {
            (self.on_outside)(&line[pos..hit]);
        }
        *self.in_html_comment = true;
        self.saw_comment = true;
        Some(hit + 4)
    }
}

fn scan_html_comments_on_line_with_mode(
    line: &str,
    in_html_comment: &mut bool,
    mode: &mut CommentScanMode<'_>,
    mut on_outside: impl FnMut(&str),
    on_comment: impl FnMut(&str, bool),
) -> bool {
    let bytes = line.as_bytes();
    let has_backtick = memchr::memchr(b'`', bytes).is_some();
    if *mode.code_ticks > 0 && !has_backtick {
        if !line.is_empty() {
            on_outside(line);
        }
        return false;
    }
    if !(*in_html_comment
        || *mode.code_ticks != 0
        || line.contains("<!--")
        || mode.respect_inline_code && mode.para_closing_runs.is_some() && has_backtick)
    {
        if !line.is_empty() {
            on_outside(line);
        }
        return false;
    }

    let last_close = (!mode.allow_unclosed).then(|| line.rfind("-->")).flatten();
    if !mode.allow_unclosed
        && !*in_html_comment
        && *mode.code_ticks == 0
        && last_close.is_none()
        && !line.contains("<!-->")
        && !line.contains("<!--->")
    {
        if !line.is_empty() {
            on_outside(line);
        }
        return false;
    }

    let saw_comment = *in_html_comment;
    let mut ctx = CommentScanCtx {
        allow_unclosed: mode.allow_unclosed,
        last_close,
        in_html_comment,
        saw_comment,
        on_outside,
        on_comment,
    };
    let mut sup = SuppressedCursor::new(mode.suppressed_spans, mode.suppressed_offset);
    if mode.respect_inline_code && (has_backtick || *mode.code_ticks > 0) {
        scan_html_comments_with_backticks(
            line,
            mode.line_idx,
            mode.code_ticks,
            mode.para_closing_runs,
            &mut sup,
            &mut ctx,
        );
    } else {
        scan_html_comments_plain(line, mode.respect_inline_code, &mut sup, &mut ctx);
    }
    ctx.saw_comment
}

struct SuppressedCursor<'a> {
    spans: &'a [(usize, usize)],
    offset: usize,
    idx: usize,
}

impl<'a> SuppressedCursor<'a> {
    const fn new(spans: &'a [(usize, usize)], offset: usize) -> Self {
        Self {
            spans,
            offset,
            idx: 0,
        }
    }

    fn current_at_or_after(&mut self, pos: usize) -> Option<(usize, usize)> {
        let abs = self.offset.saturating_add(pos);
        while self.idx < self.spans.len() {
            let (raw_s, raw_e) = self.spans[self.idx];
            if raw_e <= abs {
                self.idx += 1;
                continue;
            }
            return Some((
                raw_s.saturating_sub(self.offset),
                raw_e.saturating_sub(self.offset),
            ));
        }
        None
    }

    fn try_skip_covering(
        &mut self,
        line: &str,
        pos: usize,
        check_at: usize,
        on_outside: &mut impl FnMut(&str),
    ) -> Option<usize> {
        let (s, e) = self.current_at_or_after(pos)?;
        if check_at < s {
            return None;
        }
        let end = e.min(line.len());
        on_outside(&line[pos..end]);
        Some(end)
    }
}

fn step_open_comment<F1, F2>(
    line: &str,
    pos: usize,
    ctx: &mut CommentScanCtx<'_, F1, F2>,
) -> Option<usize>
where
    F1: FnMut(&str),
    F2: FnMut(&str, bool),
{
    ctx.saw_comment = true;
    if let Some(rel) = line[pos..].find("-->") {
        (ctx.on_comment)(&line[pos..pos + rel], true);
        *ctx.in_html_comment = false;
        Some(pos + rel + 3)
    } else {
        (ctx.on_comment)(&line[pos..], false);
        None
    }
}

fn scan_html_comments_plain<F1, F2>(
    line: &str,
    respect_inline_code: bool,
    sup: &mut SuppressedCursor<'_>,
    ctx: &mut CommentScanCtx<'_, F1, F2>,
) where
    F1: FnMut(&str),
    F2: FnMut(&str, bool),
{
    let bytes = line.as_bytes();
    let mut pos = 0usize;
    let mut tag_idx: Option<InlineHtmlLineIndex> = None;
    while pos < bytes.len() {
        if *ctx.in_html_comment {
            let Some(next) = step_open_comment(line, pos, ctx) else {
                break;
            };
            pos = next;
            continue;
        }
        if let Some(end) = sup.try_skip_covering(line, pos, pos, &mut ctx.on_outside) {
            pos = end;
            continue;
        }
        if let Some(rel) = memchr::memchr(b'<', &bytes[pos..]) {
            let hit = pos + rel;
            if let Some(end) = sup.try_skip_covering(line, pos, hit, &mut ctx.on_outside) {
                pos = end;
                continue;
            }
            if respect_inline_code && is_backslash_escaped(bytes, hit) {
                (ctx.on_outside)(&line[pos..=hit]);
                pos = hit + 1;
                continue;
            }
            if bytes[hit..].starts_with(b"<!--") {
                let Some(next_pos) = ctx.consume_open_comment(line, pos, hit) else {
                    break;
                };
                pos = next_pos;
            } else {
                let idx = tag_idx.get_or_insert_with(|| InlineHtmlLineIndex::build(bytes));
                if let Some(tag_end) = try_skip_inline_html_tag(bytes, hit, idx) {
                    (ctx.on_outside)(&line[pos..tag_end]);
                    pos = tag_end;
                } else {
                    (ctx.on_outside)(&line[pos..=hit]);
                    pos = hit + 1;
                }
            }
        } else {
            (ctx.on_outside)(&line[pos..]);
            break;
        }
    }
}

fn scan_html_comments_with_backticks<F1, F2>(
    line: &str,
    line_idx: usize,
    code_ticks: &mut usize,
    para_closing_runs: Option<&HashMap<usize, usize>>,
    sup: &mut SuppressedCursor<'_>,
    ctx: &mut CommentScanCtx<'_, F1, F2>,
) where
    F1: FnMut(&str),
    F2: FnMut(&str, bool),
{
    let bytes = line.as_bytes();
    let mut pos = 0usize;
    let mut last_pos_by_run_len: Option<HashMap<usize, usize>> = None;
    let mut tag_idx: Option<InlineHtmlLineIndex> = None;

    while pos < bytes.len() {
        if *ctx.in_html_comment {
            let Some(next) = step_open_comment(line, pos, ctx) else {
                break;
            };
            pos = next;
            continue;
        }
        if *code_ticks == 0
            && let Some(end) = sup.try_skip_covering(line, pos, pos, &mut ctx.on_outside)
        {
            pos = end;
            continue;
        }

        let needle = if *code_ticks > 0 {
            memchr::memchr(b'`', &bytes[pos..])
        } else {
            memchr::memchr2(b'`', b'<', &bytes[pos..])
        };
        let Some(rel) = needle else {
            (ctx.on_outside)(&line[pos..]);
            break;
        };
        let hit = pos + rel;
        if *code_ticks == 0
            && let Some(end) = sup.try_skip_covering(line, pos, hit, &mut ctx.on_outside)
        {
            pos = end;
            continue;
        }
        if bytes[hit] == b'`' {
            // CommonMark §6.1: outside code spans, a backslash escapes only the single backtick it precedes.
            if *code_ticks == 0 && is_backslash_escaped(bytes, hit) {
                (ctx.on_outside)(&line[pos..=hit]);
                pos = hit + 1;
                continue;
            }
            let run = count_backtick_run(bytes, hit);
            (ctx.on_outside)(&line[pos..hit + run]);
            pos = hit + run;
            if *code_ticks == 0 {
                let map = last_pos_by_run_len
                    .get_or_insert_with(|| compute_last_backtick_run_positions(bytes));
                let closes_here = map.get(&run).is_some_and(|&last_start| last_start >= pos);
                let closes_later = para_closing_runs
                    .and_then(|m| m.get(&run))
                    .is_some_and(|&last_line| last_line > line_idx);
                if closes_here || closes_later {
                    *code_ticks = run;
                }
            } else if run == *code_ticks {
                *code_ticks = 0;
            }
        } else if is_backslash_escaped(bytes, hit) {
            (ctx.on_outside)(&line[pos..=hit]);
            pos = hit + 1;
        } else if bytes[hit..].starts_with(b"<!--") {
            let Some(next_pos) = ctx.consume_open_comment(line, pos, hit) else {
                break;
            };
            pos = next_pos;
        } else {
            let idx = tag_idx.get_or_insert_with(|| InlineHtmlLineIndex::build(bytes));
            if let Some(tag_end) = try_skip_inline_html_tag(bytes, hit, idx) {
                (ctx.on_outside)(&line[pos..tag_end]);
                pos = tag_end;
            } else {
                (ctx.on_outside)(&line[pos..=hit]);
                pos = hit + 1;
            }
        }
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/markdown_text/mod.rs"]
mod tests;
