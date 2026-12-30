use crate::extractors::markdown_text::{parse_atx_heading, parse_markdown_list_marker_col};

use super::{RawDirective, truncate_claim_text};

pub(super) enum MarkdownClaimSource {
    Inline(String),
    Standalone { group_start: usize },
}

pub(super) struct MarkdownDirectiveLine {
    pub(super) line_idx: usize,
    pub(super) directives: Vec<String>,
    pub(super) claim_source: MarkdownClaimSource,
}

pub(super) struct MarkdownScanCtx<'a> {
    pub(super) lines: &'a [&'a str],
    pub(super) skip_lines: &'a [bool],
    pub(super) atx_headings: &'a [bool],
    pub(super) bq_depths: &'a [usize],
    pub(super) bq_content_starts: &'a [usize],
    pub(super) standalone: &'a [bool],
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

pub(super) fn build_markdown_raw_directives(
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
    if g_start > 0 && ctx.bq_depths[g_start - 1] >= ctx.bq_depths[g_start] {
        if index.next_content_line[g_start - 1] == g_start - 1 {
            return cached_preceding_claim(ctx, g_start - 1, last_preceding_claim);
        }
        if ctx.skip_lines[g_start - 1]
            && let Some(fenced) =
                cached_preceding_fenced_claim(ctx, g_start - 1, last_preceding_claim)
        {
            return fenced;
        }
    }

    let content_start = index.next_content_line[index.group_end[g_start] + 1];
    if content_start < ctx.lines.len()
        && content_start > index.group_end[g_start] + 1
        && ctx.is_atx(content_start)
        && let Some(prev) = index.prev_content_line[g_start]
        && ctx.bq_depths[prev] >= ctx.bq_depths[g_start]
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

fn cached_preceding_fenced_claim(
    ctx: &MarkdownScanCtx<'_>,
    end_idx: usize,
    cache: &mut Option<(usize, String)>,
) -> Option<String> {
    if let Some((cached_end, cached_claim)) = cache
        && *cached_end == end_idx
    {
        return Some(cached_claim.clone());
    }
    let (ch, close_len) = closing_fence_marker(ctx.line_content(end_idx))?;
    let base_depth = ctx.bq_depths[end_idx];
    let mut start = end_idx;
    let mut found_open = false;
    while start > 0 {
        let prev = start - 1;
        if !ctx.skip_lines[prev] || ctx.bq_depths[prev] != base_depth {
            break;
        }
        start = prev;
        if is_matching_open_fence(ctx.line_content(prev), ch, close_len) {
            found_open = true;
            break;
        }
    }
    if !found_open {
        return None;
    }
    let raw = ctx.lines[start..=end_idx]
        .iter()
        .map(|l| l.trim())
        .collect::<Vec<_>>()
        .join("\n");
    let computed = truncate_claim_text(&raw);
    *cache = Some((end_idx, computed.clone()));
    Some(computed)
}

fn closing_fence_marker(line: &str) -> Option<(u8, usize)> {
    let trimmed = line.trim_matches([' ', '\t']);
    let &ch = trimmed.as_bytes().first()?;
    if !matches!(ch, b'`' | b'~') || trimmed.len() < 3 {
        return None;
    }
    trimmed
        .bytes()
        .all(|b| b == ch)
        .then_some((ch, trimmed.len()))
}

fn is_matching_open_fence(line: &str, ch: u8, close_len: usize) -> bool {
    let trimmed = line.trim_start_matches([' ', '\t']);
    let run = trimmed.bytes().take_while(|&b| b == ch).count();
    run >= 3 && run <= close_len && (ch != b'`' || !trimmed[run..].contains('`'))
}

fn is_markdown_table_row(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed.starts_with('|') && trimmed[1..].contains('|')
}

#[cfg(test)]
#[path = "../../tests/unit/scanner/markdown_claims.rs"]
mod tests;
