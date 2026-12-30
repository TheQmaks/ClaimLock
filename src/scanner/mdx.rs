use std::collections::HashMap;

use crate::extractors::markdown_text::MarkdownLineMask;

use super::markdown::{DirectiveLineCollector, LineCommentScanCtx, LineCommentScanOutcome};
use super::strip_claimlock_prefix;

pub(super) struct MdxJsxPendingLine {
    line_idx: usize,
    directives: Vec<String>,
    inline_outside: Option<String>,
}

#[derive(Default)]
pub(super) struct PendingCommentBuffer {
    pub(super) active: bool,
    pub(super) directive_count: usize,
    lines: Vec<MdxJsxPendingLine>,
}

impl PendingCommentBuffer {
    pub(super) fn clear(&mut self) {
        self.active = false;
        self.directive_count = 0;
        self.lines.clear();
    }

    pub(super) fn push_line(
        &mut self,
        line_idx: usize,
        directive: Option<String>,
        inline_outside: Option<String>,
        max_collect: usize,
    ) {
        self.active = true;
        if self.directive_count >= max_collect {
            return;
        }
        let directives = if let Some(d) = directive {
            self.directive_count += 1;
            vec![d]
        } else {
            Vec::new()
        };
        self.lines.push(MdxJsxPendingLine {
            line_idx,
            directives,
            inline_outside,
        });
    }

    pub(super) fn commit(&mut self, acc: &mut DirectiveLineCollector) {
        for entry in self.lines.drain(..) {
            match entry.inline_outside {
                Some(outside) => {
                    acc.record_line(entry.line_idx, true, true, outside, entry.directives);
                }
                None => {
                    acc.record_line(entry.line_idx, true, false, String::new(), entry.directives);
                }
            }
        }
        self.active = false;
        self.directive_count = 0;
    }

    pub(super) fn try_scan_line(
        &mut self,
        idx: usize,
        line: &str,
        masks: &MarkdownLineMask,
        max_collect: usize,
        acc: &mut DirectiveLineCollector,
    ) -> bool {
        if masks.inside_html_comment[idx]
            || masks.in_raw_html_block[idx]
            || (!self.active && !line.contains("{/*"))
        {
            return false;
        }
        let remaining = max_collect.saturating_sub(acc.total_found());
        let ctx = LineCommentScanCtx {
            line,
            line_idx: idx,
            is_atx: masks.atx_heading[idx],
            respect_inline_code: true,
            remaining,
            pending_cap: remaining.saturating_sub(self.directive_count),
            in_html_comment: false,
            code_ticks: masks.code_ticks_in[idx],
            para_closing_runs: masks.para_closing_runs[idx].as_deref(),
            suppressed_spans: masks.suppressed_spans[idx].as_slice(),
        };
        let outcome = scan_mdx_jsx_comment_line(&ctx, self.active);
        self.record_outcome(idx, outcome, remaining, acc);
        true
    }

    pub(super) fn record_outcome(
        &mut self,
        idx: usize,
        outcome: LineCommentScanOutcome,
        remaining: usize,
        acc: &mut DirectiveLineCollector,
    ) {
        if outcome.saw_closed_comment && self.active {
            self.commit(acc);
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
        if self.active {
            self.push_line(idx, outcome.pending_directive, None, remaining);
        } else {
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
                self.push_line(idx, outcome.pending_directive, inline_outside, remaining);
            } else {
                self.active = true;
            }
        }
    }
}

struct MdxLineScanner<'a> {
    ctx: &'a LineCommentScanCtx<'a>,
    outside: Option<String>,
    saw_non_ws_outside: bool,
    saw_closed_comment: bool,
    closed_directives: Vec<String>,
    pending_directive: Option<String>,
    active_jsx: bool,
    code_ticks: usize,
    sup_idx: usize,
    last_ticks_by_len: Option<HashMap<usize, usize>>,
}

impl<'a> MdxLineScanner<'a> {
    fn new(ctx: &'a LineCommentScanCtx<'a>, in_jsx_comment: bool) -> Self {
        let collect_outside = ctx.remaining > 0 && ctx.line.contains("claimlock:");
        Self {
            ctx,
            outside: collect_outside.then(String::new),
            saw_non_ws_outside: false,
            saw_closed_comment: false,
            closed_directives: Vec::new(),
            pending_directive: None,
            active_jsx: in_jsx_comment,
            code_ticks: ctx.code_ticks,
            sup_idx: 0,
            last_ticks_by_len: None,
        }
    }

    fn push_outside(&mut self, chunk: &str) {
        if !self.saw_non_ws_outside {
            if chunk.trim().is_empty() {
                return;
            }
            self.saw_non_ws_outside = true;
        }
        if let Some(buf) = self.outside.as_mut() {
            buf.push_str(chunk);
        }
    }

    fn step_active_comment(&mut self, pos: usize) -> Option<usize> {
        let line = self.ctx.line;
        if let Some((body_end, close_end)) = find_jsx_comment_close(line, pos) {
            self.saw_closed_comment = true;
            if self.closed_directives.len() < self.ctx.remaining
                && let Some(body) = strip_claimlock_prefix(&line[pos..body_end])
            {
                self.closed_directives.push(body.to_owned());
            }
            self.active_jsx = false;
            Some(close_end)
        } else {
            if self.ctx.pending_cap > 0
                && self.pending_directive.is_none()
                && let Some(body) = strip_claimlock_prefix(&line[pos..])
            {
                self.pending_directive = Some(body.to_owned());
            }
            None
        }
    }

    fn step_backtick(&mut self, pos: usize, hit: usize) -> usize {
        let line = self.ctx.line;
        let bytes = line.as_bytes();
        if self.code_ticks == 0 && is_backslash_escaped(bytes, hit) {
            self.push_outside(&line[pos..=hit]);
            return hit + 1;
        }
        let run = count_backtick_run(bytes, hit);
        self.push_outside(&line[pos..hit + run]);
        let next = hit + run;
        if self.code_ticks == 0 {
            let map = self
                .last_ticks_by_len
                .get_or_insert_with(|| compute_last_backtick_runs(bytes));
            let closes_here = map.get(&run).is_some_and(|&last_start| last_start >= next);
            let closes_later = self
                .ctx
                .para_closing_runs
                .and_then(|m| m.get(&run))
                .is_some_and(|&last_line| last_line > self.ctx.line_idx);
            if closes_here || closes_later {
                self.code_ticks = run;
            }
        } else if run == self.code_ticks {
            self.code_ticks = 0;
        }
        next
    }

    fn step_open_brace(&mut self, pos: usize, hit: usize) -> Option<usize> {
        let line = self.ctx.line;
        let bytes = line.as_bytes();
        if self.ctx.respect_inline_code && is_backslash_escaped(bytes, hit) {
            self.push_outside(&line[pos..=hit]);
            return Some(hit + 1);
        }
        if !bytes[hit..].starts_with(b"{/*") {
            self.push_outside(&line[pos..=hit]);
            return Some(hit + 1);
        }
        let body_start = hit + 3;
        if let Some((body_end, close_end)) = find_jsx_comment_close(line, body_start) {
            if hit > pos {
                self.push_outside(&line[pos..hit]);
            }
            self.saw_closed_comment = true;
            if self.closed_directives.len() < self.ctx.remaining
                && let Some(body) = strip_claimlock_prefix(&line[body_start..body_end])
            {
                self.closed_directives.push(body.to_owned());
            }
            return Some(close_end);
        }
        if self.ctx.is_atx {
            self.push_outside(&line[pos..]);
            return None;
        }
        if hit > pos {
            self.push_outside(&line[pos..hit]);
        }
        self.active_jsx = true;
        if self.ctx.pending_cap > 0
            && self.pending_directive.is_none()
            && let Some(body) = strip_claimlock_prefix(&line[body_start..])
        {
            self.pending_directive = Some(body.to_owned());
        }
        None
    }

    fn run(mut self) -> LineCommentScanOutcome {
        let line = self.ctx.line;
        let bytes = line.as_bytes();
        let mut pos = 0usize;

        while pos < bytes.len() {
            if self.active_jsx {
                let Some(next) = self.step_active_comment(pos) else {
                    break;
                };
                pos = next;
                continue;
            }
            if self.code_ticks == 0
                && let Some(end) =
                    skip_suppressed_at(self.ctx.suppressed_spans, &mut self.sup_idx, pos, pos)
            {
                let clamped = end.min(line.len());
                self.push_outside(&line[pos..clamped]);
                pos = clamped;
                continue;
            }
            let needle = if !self.ctx.respect_inline_code {
                memchr::memchr(b'{', &bytes[pos..])
            } else if self.code_ticks > 0 {
                memchr::memchr(b'`', &bytes[pos..])
            } else {
                memchr::memchr2(b'`', b'{', &bytes[pos..])
            };
            let Some(rel) = needle else {
                self.push_outside(&line[pos..]);
                break;
            };
            let hit = pos + rel;
            if self.code_ticks == 0
                && let Some(end) =
                    skip_suppressed_at(self.ctx.suppressed_spans, &mut self.sup_idx, pos, hit)
            {
                let clamped = end.min(line.len());
                self.push_outside(&line[pos..clamped]);
                pos = clamped;
                continue;
            }
            if bytes[hit] == b'`' {
                pos = self.step_backtick(pos, hit);
            } else if let Some(next) = self.step_open_brace(pos, hit) {
                pos = next;
            } else {
                break;
            }
        }

        LineCommentScanOutcome {
            saw_closed_comment: self.saw_closed_comment,
            saw_non_ws_outside: self.saw_non_ws_outside,
            outside: self.outside.unwrap_or_default(),
            closed_directives: self.closed_directives,
            pending_directive: self.pending_directive,
            ended_in_comment: self.active_jsx,
        }
    }
}

/// Scans a single MDX line for JSX comments (`{/* ... */}`), honoring inline backtick code spans,
/// backslash escapes (`\{/*`), suppressed Markdown spans, and multi-line JSX comment state.
pub(super) fn scan_mdx_jsx_comment_line(
    ctx: &LineCommentScanCtx<'_>,
    in_jsx_comment: bool,
) -> LineCommentScanOutcome {
    MdxLineScanner::new(ctx, in_jsx_comment).run()
}

/// Finds the first `*/` followed by optional horizontal whitespace and `}`, returning
/// `(star_slash_start, byte_after_closing_brace)`.
fn find_jsx_comment_close(line: &str, from: usize) -> Option<(usize, usize)> {
    let bytes = line.as_bytes();
    let mut search = from;
    while let Some(rel) = line[search..].find("*/") {
        let star_pos = search + rel;
        let mut after = star_pos + 2;
        while after < bytes.len() && matches!(bytes[after], b' ' | b'\t') {
            after += 1;
        }
        if bytes.get(after) == Some(&b'}') {
            return Some((star_pos, after + 1));
        }
        search = star_pos + 2;
    }
    None
}

fn skip_suppressed_at(
    spans: &[(usize, usize)],
    idx: &mut usize,
    pos: usize,
    check_at: usize,
) -> Option<usize> {
    while *idx < spans.len() && spans[*idx].1 <= pos {
        *idx += 1;
    }
    let &(s, e) = spans.get(*idx)?;
    (check_at >= s).then_some(e)
}

fn count_backtick_run(bytes: &[u8], start: usize) -> usize {
    bytes[start..].iter().take_while(|&&b| b == b'`').count()
}

fn is_backslash_escaped(bytes: &[u8], idx: usize) -> bool {
    let mut count = 0usize;
    let mut cur = idx;
    while cur > 0 && bytes[cur - 1] == b'\\' {
        count += 1;
        cur -= 1;
    }
    count % 2 == 1
}

fn compute_last_backtick_runs(bytes: &[u8]) -> HashMap<usize, usize> {
    let mut map = HashMap::new();
    let mut i = 0usize;
    while let Some(rel) = memchr::memchr(b'`', &bytes[i..]) {
        let start = i + rel;
        let run = count_backtick_run(bytes, start);
        map.insert(run, start);
        i = start + run;
    }
    map
}

#[cfg(test)]
#[path = "../../tests/unit/scanner/mdx.rs"]
mod tests;
