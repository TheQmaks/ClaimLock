use std::collections::HashMap;

use crate::extractors::extension_lowercase;
use crate::extractors::markdown_text::{
    HtmlLexState, MarkdownLineMask, ParaCommentScan, parse_atx_heading,
    parse_markdown_list_marker_col, scan_html_comments_on_line_with_para_segments,
    scan_inline_html_comments_on_line, scan_markdown_line_mask,
};

use super::mdx::PendingCommentBuffer;
use super::{MAX_DIRECTIVES_PER_FILE, RawDirective, strip_claimlock_prefix, truncate_claim_text};

enum MarkdownClaimSource {
    Inline(String),
    Standalone { group_start: usize },
}

pub(super) struct MarkdownDirectiveLine {
    line_idx: usize,
    directives: Vec<String>,
    claim_source: MarkdownClaimSource,
}

pub(super) fn is_html_path(rel_path: &str) -> bool {
    matches!(
        extension_lowercase(rel_path).as_deref(),
        Some("html" | "htm" | "xml")
    )
}

pub(super) fn is_xml_path(rel_path: &str) -> bool {
    extension_lowercase(rel_path).as_deref() == Some("xml")
}

pub(super) fn is_mdx_path(rel_path: &str) -> bool {
    extension_lowercase(rel_path).as_deref() == Some("mdx")
}

pub(super) fn scan_markdown_or_mdx(text: &str, is_mdx: bool) -> Vec<RawDirective> {
    scan_markdown_impl(text, is_mdx)
}

#[cfg(test)]
pub(super) fn scan_markdown_or_html(text: &str, is_markdown: bool) -> Vec<RawDirective> {
    if is_markdown {
        scan_markdown_impl(text, false)
    } else {
        scan_html_or_xml(text, false)
    }
}

pub(super) fn scan_html_or_xml(text: &str, is_xml: bool) -> Vec<RawDirective> {
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    let lines: Vec<&str> = text.split('\n').collect();
    let max_collect = MAX_DIRECTIVES_PER_FILE + 1;
    let (standalone, directive_lines) = collect_html_directive_lines(&lines, is_xml, max_collect);
    let no_flags = vec![false; lines.len()];
    let no_offsets = vec![0usize; lines.len()];
    let ctx = MarkdownScanCtx {
        lines: &lines,
        skip_lines: &no_flags,
        atx_headings: &no_flags,
        bq_depths: &no_offsets,
        bq_content_starts: &no_offsets,
        standalone: &standalone,
    };
    build_markdown_raw_directives(&ctx, directive_lines, max_collect)
}

fn scan_markdown_impl(text: &str, is_mdx: bool) -> Vec<RawDirective> {
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    let lines: Vec<&str> = text.split('\n').collect();
    let masks = scan_markdown_line_mask(&lines);
    let max_collect = MAX_DIRECTIVES_PER_FILE + 1;
    let (standalone, directive_lines) =
        collect_markdown_directive_lines(&lines, &masks, is_mdx, max_collect);

    let ctx = MarkdownScanCtx {
        lines: &lines,
        skip_lines: &masks.code_or_frontmatter,
        atx_headings: &masks.atx_heading,
        bq_depths: &masks.bq_depths,
        bq_content_starts: &masks.bq_content_starts,
        standalone: &standalone,
    };
    build_markdown_raw_directives(&ctx, directive_lines, max_collect)
}

pub(super) struct DirectiveLineCollector {
    standalone: Vec<bool>,
    directive_lines: Vec<MarkdownDirectiveLine>,
    current_group_start: Option<usize>,
    total_found: usize,
}

impl DirectiveLineCollector {
    pub(super) fn new(line_count: usize) -> Self {
        Self {
            standalone: vec![false; line_count],
            directive_lines: Vec::new(),
            current_group_start: None,
            total_found: 0,
        }
    }

    pub(super) const fn total_found(&self) -> usize {
        self.total_found
    }

    pub(super) const fn reset_group(&mut self) {
        self.current_group_start = None;
    }

    pub(super) fn into_parts(self) -> (Vec<bool>, Vec<MarkdownDirectiveLine>) {
        (self.standalone, self.directive_lines)
    }

    pub(super) fn record_line(
        &mut self,
        idx: usize,
        saw_comment: bool,
        saw_non_ws_outside: bool,
        outside: String,
        directives: Vec<String>,
    ) {
        if saw_comment && !saw_non_ws_outside {
            self.standalone[idx] = true;
            let group_start = *self.current_group_start.get_or_insert(idx);
            if !directives.is_empty() {
                self.total_found += directives.len();
                self.directive_lines.push(MarkdownDirectiveLine {
                    line_idx: idx,
                    directives,
                    claim_source: MarkdownClaimSource::Standalone { group_start },
                });
            }
        } else {
            self.current_group_start = None;
            if !directives.is_empty() {
                self.total_found += directives.len();
                self.directive_lines.push(MarkdownDirectiveLine {
                    line_idx: idx,
                    directives,
                    claim_source: MarkdownClaimSource::Inline(outside),
                });
            }
        }
    }
}

pub(super) fn scan_html_lex_line(
    lex: &mut HtmlLexState,
    line: &str,
    remaining: usize,
) -> (bool, bool, String, Vec<String>) {
    let collect_outside = remaining > 0 && line.contains("claimlock:");
    let mut outside = String::new();
    let mut saw_non_ws_outside = false;
    let mut directives = Vec::new();

    let saw_comment = lex.scan_line(
        line,
        |chunk| {
            if !saw_non_ws_outside {
                if chunk.trim().is_empty() {
                    return;
                }
                saw_non_ws_outside = true;
            }
            if collect_outside {
                outside.push_str(chunk);
            }
        },
        |segment| {
            if directives.len() < remaining
                && let Some(body) = strip_claimlock_prefix(segment)
            {
                directives.push(body.to_owned());
            }
        },
    );

    (saw_comment, saw_non_ws_outside, outside, directives)
}

fn collect_html_directive_lines(
    lines: &[&str],
    is_xml: bool,
    max_collect: usize,
) -> (Vec<bool>, Vec<MarkdownDirectiveLine>) {
    let mut acc = DirectiveLineCollector::new(lines.len());
    let mut lex = HtmlLexState::new(is_xml);

    for (idx, &line) in lines.iter().enumerate() {
        let remaining = max_collect.saturating_sub(acc.total_found);
        let (saw_comment, saw_non_ws_outside, outside, directives) =
            scan_html_lex_line(&mut lex, line, remaining);
        acc.record_line(idx, saw_comment, saw_non_ws_outside, outside, directives);
    }

    (acc.standalone, acc.directive_lines)
}

pub(super) struct LineCommentScanOutcome {
    pub(super) saw_closed_comment: bool,
    pub(super) saw_non_ws_outside: bool,
    pub(super) outside: String,
    pub(super) closed_directives: Vec<String>,
    pub(super) pending_directive: Option<String>,
    pub(super) ended_in_comment: bool,
}

fn collect_markdown_directive_lines(
    lines: &[&str],
    masks: &MarkdownLineMask,
    is_mdx: bool,
    max_collect: usize,
) -> (Vec<bool>, Vec<MarkdownDirectiveLine>) {
    if is_mdx {
        return super::mdx::collect_mdx_directive_lines(lines, masks, max_collect);
    }
    let mut acc = DirectiveLineCollector::new(lines.len());
    let mut pending = PendingCommentBuffer::default();
    let mut active_type6: Option<(usize, HtmlLexState)> = None;
    let mut prev_bq_depth = 0usize;

    for (idx, &raw_line) in lines.iter().enumerate() {
        let bq_depth = masks.bq_depths[idx];
        let in_comment_in = masks.inside_html_comment[idx];
        if bq_depth != prev_bq_depth {
            acc.current_group_start = None;
        }
        prev_bq_depth = bq_depth;

        let line = &raw_line[masks.bq_content_starts[idx]..];
        let type6_id = masks.type6_html_block_id[idx];
        if type6_id != 0 {
            pending.clear();
            let lex = match &mut active_type6 {
                Some((id, lex)) if *id == type6_id => lex,
                slot => &mut slot.insert((type6_id, HtmlLexState::new(false))).1,
            };
            let remaining = max_collect.saturating_sub(acc.total_found);
            let (saw_comment, saw_non_ws_outside, outside, directives) =
                scan_html_lex_line(lex, line, remaining);
            acc.record_line(idx, saw_comment, saw_non_ws_outside, outside, directives);
            continue;
        }
        active_type6 = None;

        if !in_comment_in || masks.code_or_frontmatter[idx] {
            pending.clear();
        }
        if masks.code_or_frontmatter[idx] {
            acc.current_group_start = None;
            continue;
        }
        if !in_comment_in && !line.contains("<!--") {
            acc.current_group_start = None;
            continue;
        }
        let is_atx = !in_comment_in && masks.atx_heading[idx];
        let remaining = max_collect.saturating_sub(acc.total_found);
        let suppressed_spans = if masks.in_raw_html_block[idx] {
            &[][..]
        } else {
            masks.suppressed_spans[idx].as_slice()
        };
        let outcome = scan_markdown_directive_line(&LineCommentScanCtx {
            line,
            line_idx: idx,
            is_atx,
            respect_inline_code: !masks.in_raw_html_block[idx],
            remaining,
            pending_cap: remaining.saturating_sub(pending.directive_count),
            in_html_comment: in_comment_in,
            code_ticks: masks.code_ticks_in[idx],
            para_closing_runs: masks.para_closing_runs[idx].as_deref(),
            suppressed_spans,
        });

        record_markdown_line_outcome(
            idx,
            outcome,
            masks.type2_comment_open_out[idx],
            remaining,
            &mut pending,
            &mut acc,
        );
    }

    pending.clear();
    (acc.standalone, acc.directive_lines)
}

fn record_markdown_line_outcome(
    idx: usize,
    outcome: LineCommentScanOutcome,
    type2_open_out: bool,
    remaining: usize,
    pending: &mut PendingCommentBuffer,
    acc: &mut DirectiveLineCollector,
) {
    if outcome.saw_closed_comment && pending.active {
        pending.commit(acc);
    }

    if !outcome.ended_in_comment {
        acc.record_line(
            idx,
            outcome.saw_closed_comment,
            outcome.saw_non_ws_outside,
            outcome.outside,
            outcome.closed_directives,
        );
        return;
    }

    if type2_open_out {
        let mut all = outcome.closed_directives;
        if let Some(d) = outcome.pending_directive
            && all.len() < remaining
        {
            all.push(d);
        }
        acc.record_line(idx, true, outcome.saw_non_ws_outside, outcome.outside, all);
    } else if pending.active {
        // Continuing inside an unclosed inline comment with no `-->` on this line.
        pending.push_line(idx, outcome.pending_directive, None, remaining);
    } else {
        // Closed portion (if any) records immediately; trailing unclosed inline `<!--`
        // buffers until a matching `-->` closes it on a subsequent line.
        let inline_outside = if outcome.saw_closed_comment || outcome.saw_non_ws_outside {
            acc.record_line(
                idx,
                outcome.saw_closed_comment,
                outcome.saw_non_ws_outside,
                outcome.outside.clone(),
                outcome.closed_directives,
            );
            outcome.saw_non_ws_outside.then_some(outcome.outside)
        } else {
            None
        };
        if inline_outside.is_some()
            || outcome.pending_directive.is_some()
            || !outcome.saw_closed_comment
        {
            pending.push_line(idx, outcome.pending_directive, inline_outside, remaining);
        } else {
            pending.active = true;
        }
    }
}

pub(super) struct LineCommentScanCtx<'a> {
    pub(super) line: &'a str,
    pub(super) line_idx: usize,
    pub(super) is_atx: bool,
    pub(super) respect_inline_code: bool,
    pub(super) remaining: usize,
    pub(super) pending_cap: usize,
    pub(super) in_html_comment: bool,
    pub(super) code_ticks: usize,
    pub(super) para_closing_runs: Option<&'a HashMap<usize, usize>>,
    pub(super) suppressed_spans: &'a [(usize, usize)],
}

fn scan_markdown_directive_line(ctx: &LineCommentScanCtx<'_>) -> LineCommentScanOutcome {
    let line = ctx.line;
    let remaining = ctx.remaining;
    let pending_cap = ctx.pending_cap;
    let mut in_html_comment = ctx.in_html_comment;
    let mut code_ticks = ctx.code_ticks;
    let collect_outside = remaining > 0 && line.contains("claimlock:");
    let mut outside = String::new();
    let mut saw_non_ws_outside = false;
    let mut saw_closed_comment = false;
    let mut closed_directives = Vec::new();
    let mut pending_directive = None;

    let on_outside = |chunk: &str| {
        if !saw_non_ws_outside {
            if chunk.trim().is_empty() {
                return;
            }
            saw_non_ws_outside = true;
        }
        if collect_outside {
            outside.push_str(chunk);
        }
    };
    if ctx.is_atx {
        saw_closed_comment = scan_inline_html_comments_on_line(line, true, on_outside, |segment| {
            if closed_directives.len() < remaining
                && let Some(body) = strip_claimlock_prefix(segment)
            {
                closed_directives.push(body.to_owned());
            }
        });
        in_html_comment = false;
    } else {
        scan_html_comments_on_line_with_para_segments(
            line,
            &mut ParaCommentScan {
                line_idx: ctx.line_idx,
                respect_inline_code: ctx.respect_inline_code,
                in_html_comment: &mut in_html_comment,
                code_ticks: &mut code_ticks,
                para_closing_runs: ctx.para_closing_runs,
                suppressed_spans: ctx.suppressed_spans,
                suppressed_offset: 0,
            },
            on_outside,
            |segment, is_closed| {
                if is_closed {
                    saw_closed_comment = true;
                    if closed_directives.len() < remaining
                        && let Some(body) = strip_claimlock_prefix(segment)
                    {
                        closed_directives.push(body.to_owned());
                    }
                } else if pending_cap > 0
                    && let Some(body) = strip_claimlock_prefix(segment)
                {
                    pending_directive = Some(body.to_owned());
                }
            },
        );
    }
    LineCommentScanOutcome {
        saw_closed_comment,
        saw_non_ws_outside,
        outside,
        closed_directives,
        pending_directive,
        ended_in_comment: in_html_comment,
    }
}

struct MarkdownScanCtx<'a> {
    lines: &'a [&'a str],
    skip_lines: &'a [bool],
    atx_headings: &'a [bool],
    bq_depths: &'a [usize],
    bq_content_starts: &'a [usize],
    standalone: &'a [bool],
}

impl<'a> MarkdownScanCtx<'a> {
    fn line_content(&self, idx: usize) -> &'a str {
        &self.lines[idx][self.bq_content_starts[idx]..]
    }

    fn is_blank(&self, idx: usize) -> bool {
        self.line_content(idx).trim().is_empty()
    }

    fn is_atx(&self, idx: usize) -> bool {
        self.atx_headings[idx] || parse_atx_heading(self.line_content(idx)).is_some()
    }

    fn is_list_item(&self, idx: usize) -> bool {
        parse_markdown_list_marker_col(self.line_content(idx)).is_some()
    }
}

struct StandaloneClaimIndex {
    next_content_line: Vec<usize>,
    prev_content_line: Vec<Option<usize>>,
    group_end: Vec<usize>,
}

impl StandaloneClaimIndex {
    fn build(ctx: &MarkdownScanCtx<'_>) -> Self {
        let line_count = ctx.lines.len();
        let mut next_content_line = vec![line_count; line_count + 1];
        let mut prev_content_line = vec![None; line_count];
        let mut group_end = vec![0usize; line_count];
        let mut prev_content = None;
        for (i, slot) in prev_content_line.iter_mut().enumerate() {
            *slot = prev_content;
            if !ctx.skip_lines[i] && !ctx.standalone[i] && !ctx.is_blank(i) {
                prev_content = Some(i);
            }
        }
        let mut next_content = line_count;
        for i in (0..line_count).rev() {
            if !ctx.skip_lines[i] && !ctx.standalone[i] && !ctx.is_blank(i) {
                next_content = i;
            }
            next_content_line[i] = next_content;
            if ctx.standalone[i] {
                group_end[i] = if i + 1 < line_count && ctx.standalone[i + 1] {
                    group_end[i + 1]
                } else {
                    i
                };
            }
        }
        Self {
            next_content_line,
            prev_content_line,
            group_end,
        }
    }
}

fn build_markdown_raw_directives(
    ctx: &MarkdownScanCtx<'_>,
    directive_lines: Vec<MarkdownDirectiveLine>,
    max_collect: usize,
) -> Vec<RawDirective> {
    let mut index: Option<StandaloneClaimIndex> = None;
    let mut out = Vec::new();
    let mut last_block_claim: Option<(usize, String)> = None;
    let mut last_preceding_claim: Option<(usize, String)> = None;
    let mut last_following_claim: Option<(usize, String)> = None;
    for entry in directive_lines {
        let claim = match entry.claim_source {
            MarkdownClaimSource::Inline(outside) => truncate_claim_text(outside.trim()),
            MarkdownClaimSource::Standalone { group_start } => match &last_block_claim {
                Some((cached_start, cached_claim)) if *cached_start == group_start => {
                    cached_claim.clone()
                }
                _ => {
                    let idx = index.get_or_insert_with(|| StandaloneClaimIndex::build(ctx));
                    let computed = resolve_standalone_claim(
                        ctx,
                        idx,
                        group_start,
                        &mut last_preceding_claim,
                        &mut last_following_claim,
                    );
                    last_block_claim = Some((group_start, computed.clone()));
                    computed
                }
            },
        };
        for body in entry.directives {
            out.push(RawDirective {
                line: entry.line_idx + 1,
                body,
                claim_text: claim.clone(),
            });
            if out.len() >= max_collect {
                return out;
            }
        }
    }
    out
}

fn resolve_standalone_claim(
    ctx: &MarkdownScanCtx<'_>,
    index: &StandaloneClaimIndex,
    g_start: usize,
    last_preceding_claim: &mut Option<(usize, String)>,
    last_following_claim: &mut Option<(usize, String)>,
) -> String {
    if g_start > 0
        && index.next_content_line[g_start - 1] == g_start - 1
        && ctx.bq_depths[g_start - 1] == ctx.bq_depths[g_start]
    {
        return cached_preceding_claim(ctx, g_start - 1, last_preceding_claim);
    }

    let content_start = index.next_content_line[index.group_end[g_start] + 1];
    if content_start < ctx.lines.len()
        && content_start > index.group_end[g_start] + 1
        && ctx.is_atx(content_start)
        && let Some(prev) = index.prev_content_line[g_start]
        && ctx.bq_depths[prev] == ctx.bq_depths[g_start]
    {
        return cached_preceding_claim(ctx, prev, last_preceding_claim);
    }
    if let Some((cached_start, cached_claim)) = last_following_claim
        && *cached_start == content_start
    {
        return cached_claim.clone();
    }
    let computed = truncate_claim_text(&collect_following_md_block_at(ctx, content_start));
    *last_following_claim = Some((content_start, computed.clone()));
    computed
}

fn cached_preceding_claim(
    ctx: &MarkdownScanCtx<'_>,
    end_idx: usize,
    cache: &mut Option<(usize, String)>,
) -> String {
    if let Some((cached_end, cached_claim)) = cache
        && *cached_end == end_idx
    {
        return cached_claim.clone();
    }
    let computed = truncate_claim_text(&collect_preceding_md_block(ctx, end_idx));
    *cache = Some((end_idx, computed.clone()));
    computed
}

fn collect_preceding_md_block(ctx: &MarkdownScanCtx<'_>, end_idx: usize) -> String {
    if ctx.is_atx(end_idx) {
        return ctx.lines[end_idx].trim().to_owned();
    }
    let base_depth = ctx.bq_depths[end_idx];
    let mut start = end_idx;
    if ctx.is_list_item(start) || is_markdown_table_row(ctx.line_content(start)) {
        return ctx.lines[start].trim().to_owned();
    }
    while start > 0 {
        let prev = start - 1;
        if ctx.skip_lines[prev]
            || ctx.standalone[prev]
            || ctx.bq_depths[prev] != base_depth
            || ctx.is_blank(prev)
            || ctx.is_atx(prev)
            || is_markdown_table_row(ctx.line_content(prev))
        {
            break;
        }
        start = prev;
        if ctx.is_list_item(start) {
            break;
        }
    }
    ctx.lines[start..=end_idx]
        .iter()
        .map(|l| l.trim())
        .collect::<Vec<_>>()
        .join("\n")
}

fn collect_following_md_block_at(ctx: &MarkdownScanCtx<'_>, start: usize) -> String {
    if start >= ctx.lines.len() {
        return String::new();
    }
    if ctx.is_atx(start) {
        return ctx.lines[start].trim().to_owned();
    }
    let base_depth = ctx.bq_depths[start];
    let mut end = start;
    while end + 1 < ctx.lines.len() {
        let next = end + 1;
        if ctx.skip_lines[next]
            || ctx.standalone[next]
            || ctx.bq_depths[next] != base_depth
            || ctx.is_blank(next)
            || ctx.is_atx(next)
            || ctx.is_list_item(next)
        {
            break;
        }
        end = next;
    }
    ctx.lines[start..=end]
        .iter()
        .map(|l| l.trim())
        .collect::<Vec<_>>()
        .join("\n")
}

fn is_markdown_table_row(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed.starts_with('|') && trimmed[1..].contains('|')
}

#[cfg(test)]
#[path = "../../tests/unit/scanner/markdown.rs"]
mod tests;
