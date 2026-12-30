use std::collections::HashMap;

use crate::extractors::markdown_text::{HtmlLexState, MarkdownLineMask};

use super::markdown::{
    DirectiveLineCollector, LineCommentScanOutcome, MarkdownDirectiveLine, scan_html_lex_line,
};
use super::strip_claimlock_prefix;

pub(super) struct PendingCommentLine {
    line_idx: usize,
    directives: Vec<String>,
    inline_outside: Option<String>,
}

#[derive(Default)]
pub(super) struct PendingCommentBuffer {
    pub(super) active: bool,
    pub(super) directive_count: usize,
    opening_inline_outside: Option<String>,
    lines: Vec<PendingCommentLine>,
}

impl PendingCommentBuffer {
    pub(super) fn clear(&mut self) {
        self.active = false;
        self.directive_count = 0;
        self.opening_inline_outside = None;
        self.lines.clear();
    }

    pub(super) fn push_line(
        &mut self,
        line_idx: usize,
        directive: Option<String>,
        inline_outside: Option<String>,
        max_collect: usize,
    ) {
        if !self.active {
            self.opening_inline_outside.clone_from(&inline_outside);
        }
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
        self.lines.push(PendingCommentLine {
            line_idx,
            directives,
            inline_outside,
        });
    }

    pub(super) fn commit(&mut self, acc: &mut DirectiveLineCollector) {
        let opening_inline = self.opening_inline_outside.take();
        for entry in self.lines.drain(..) {
            match entry.inline_outside {
                Some(outside) => {
                    acc.record_line(entry.line_idx, true, true, outside, entry.directives);
                }
                None => {
                    if let Some(ref inline_text) = opening_inline
                        && !entry.directives.is_empty()
                    {
                        acc.record_line(
                            entry.line_idx,
                            true,
                            true,
                            inline_text.clone(),
                            entry.directives,
                        );
                    } else {
                        acc.record_line(
                            entry.line_idx,
                            true,
                            false,
                            String::new(),
                            entry.directives,
                        );
                    }
                }
            }
        }
        self.active = false;
        self.directive_count = 0;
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum MdxCommentKind {
    Jsx,
    Html,
}

#[derive(Default)]
struct MdxFileScanState {
    pending: PendingCommentBuffer,
    active_kind: Option<MdxCommentKind>,
    nested_opposite: bool,
    code_ticks: usize,
    para_closing_runs: Option<HashMap<usize, usize>>,
    para_runs_computed: bool,
}

impl MdxFileScanState {
    fn reset_all(&mut self) {
        self.pending.clear();
        self.active_kind = None;
        self.nested_opposite = false;
        self.code_ticks = 0;
        self.para_closing_runs = None;
        self.para_runs_computed = false;
    }

    fn reset_inline_code(&mut self) {
        self.code_ticks = 0;
        self.para_closing_runs = None;
        self.para_runs_computed = false;
    }
}

/// Scans an `.mdx` file in a single unified left-to-right pass supporting both JSX comments
/// (`{/* ... */}`) and HTML comments (`<!-- ... -->`) on the same line or across lines,
/// keeping backticks inside JSX comments from poisoning inline code spans and keeping nested
/// disabled comments inert.
pub(super) fn collect_mdx_directive_lines(
    lines: &[&str],
    masks: &MarkdownLineMask,
    max_collect: usize,
) -> (Vec<bool>, Vec<MarkdownDirectiveLine>) {
    let mut acc = DirectiveLineCollector::new(lines.len());
    let mut state = MdxFileScanState::default();
    let mut active_type6: Option<(usize, HtmlLexState)> = None;
    let mut prev_bq_depth = 0usize;

    for (idx, &raw_line) in lines.iter().enumerate() {
        let bq_depth = masks.bq_depths[idx];
        if bq_depth != prev_bq_depth {
            acc.reset_group();
            state.reset_all();
            active_type6 = None;
        }
        prev_bq_depth = bq_depth;

        let line = &raw_line[masks.bq_content_starts[idx]..];
        let type6_id = masks.type6_html_block_id[idx];
        if state.active_kind.is_none() && type6_id != 0 && !line.contains("{/*") {
            state.reset_all();
            let lex = match &mut active_type6 {
                Some((id, lex)) if *id == type6_id => lex,
                slot => &mut slot.insert((type6_id, HtmlLexState::new(false))).1,
            };
            let remaining = max_collect.saturating_sub(acc.total_found());
            let (saw_comment, saw_non_ws_outside, outside, directives) =
                scan_html_lex_line(lex, line, remaining);
            acc.record_line(idx, saw_comment, saw_non_ws_outside, outside, directives);
            continue;
        }
        active_type6 = None;

        if state.active_kind.is_none() && masks.code_or_frontmatter[idx] {
            state.reset_all();
            acc.reset_group();
            continue;
        }
        if state.active_kind.is_none() && line.trim().is_empty() {
            state.reset_inline_code();
            acc.reset_group();
            continue;
        }
        let is_atx = state.active_kind.is_none() && masks.atx_heading[idx];
        if is_atx {
            state.reset_inline_code();
        }
        if state.active_kind.is_none()
            && state.code_ticks == 0
            && !line.contains("{/*")
            && !line.contains("<!--")
            && !line.contains('`')
        {
            acc.reset_group();
            continue;
        }
        if state.active_kind.is_none()
            && state.code_ticks == 0
            && !state.para_runs_computed
            && !is_atx
            && line.contains('`')
        {
            state.para_closing_runs = compute_mdx_para_closing_runs(lines, masks, idx);
            state.para_runs_computed = true;
        }

        let remaining = max_collect.saturating_sub(acc.total_found());
        let pending_cap = remaining.saturating_sub(state.pending.directive_count);
        let outcome = MdxUnifiedLineScanner {
            line,
            line_idx: idx,
            is_atx,
            remaining,
            pending_cap,
            para_closing_runs: state.para_closing_runs.as_ref(),
            suppressed_spans: masks.suppressed_spans[idx].as_slice(),
            outside: (remaining > 0
                && (line.contains("claimlock:") || line.contains("{/*") || line.contains("<!--")))
            .then(String::new),
            saw_non_ws_outside: false,
            saw_closed_comment: false,
            closed_directives: Vec::new(),
            pending_directive: None,
            active_kind: &mut state.active_kind,
            nested_opposite: &mut state.nested_opposite,
            code_ticks: &mut state.code_ticks,
            sup_idx: 0,
            last_ticks_by_len: None,
        }
        .run();

        if outcome.ended_in_comment {
            state.code_ticks = 0;
        }
        state
            .pending
            .record_outcome(idx, outcome, remaining, &mut acc);
    }

    state.reset_all();
    acc.into_parts()
}

struct MdxUnifiedLineScanner<'a> {
    line: &'a str,
    line_idx: usize,
    is_atx: bool,
    remaining: usize,
    pending_cap: usize,
    para_closing_runs: Option<&'a HashMap<usize, usize>>,
    suppressed_spans: &'a [(usize, usize)],
    outside: Option<String>,
    saw_non_ws_outside: bool,
    saw_closed_comment: bool,
    closed_directives: Vec<String>,
    pending_directive: Option<String>,
    active_kind: &'a mut Option<MdxCommentKind>,
    nested_opposite: &'a mut bool,
    code_ticks: &'a mut usize,
    sup_idx: usize,
    last_ticks_by_len: Option<HashMap<usize, usize>>,
}

impl MdxUnifiedLineScanner<'_> {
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

    fn record_directive(&mut self, segment: &str, is_closed: bool) {
        if *self.nested_opposite {
            return;
        }
        let Some(body) = strip_claimlock_prefix(segment) else {
            return;
        };
        if is_closed {
            if self.closed_directives.len() < self.remaining {
                self.closed_directives.push(body.to_owned());
            }
        } else if self.pending_cap > 0 && self.pending_directive.is_none() {
            self.pending_directive = Some(body.to_owned());
        }
    }

    fn update_nested_opposite(&mut self, kind: MdxCommentKind, segment: &str) {
        let (open_tok, close_tok) = match kind {
            MdxCommentKind::Jsx => ("<!--", "-->"),
            MdxCommentKind::Html => ("{/*", "*/}"),
        };
        let mut cursor = 0usize;
        while cursor < segment.len() {
            if *self.nested_opposite {
                if let Some(rel) = segment[cursor..].find(close_tok) {
                    *self.nested_opposite = false;
                    cursor += rel + close_tok.len();
                } else {
                    break;
                }
            } else if let Some(rel) = segment[cursor..].find(open_tok) {
                *self.nested_opposite = true;
                cursor += rel + open_tok.len();
            } else {
                break;
            }
        }
    }

    fn step_active_comment(&mut self, kind: MdxCommentKind, pos: usize) -> Option<usize> {
        let found = match kind {
            MdxCommentKind::Jsx => find_jsx_comment_close(self.line, pos),
            MdxCommentKind::Html => find_html_comment_close(self.line, pos),
        };
        if let Some((body_end, close_end)) = found {
            let segment = &self.line[pos..body_end];
            self.saw_closed_comment = true;
            if !*self.nested_opposite {
                self.record_directive(segment, true);
            }
            *self.active_kind = None;
            *self.nested_opposite = false;
            Some(close_end)
        } else {
            let segment = &self.line[pos..];
            if !*self.nested_opposite {
                let starts_nested = match kind {
                    MdxCommentKind::Jsx => segment.trim_start().starts_with("<!--"),
                    MdxCommentKind::Html => segment.trim_start().starts_with("{/*"),
                };
                if !starts_nested {
                    self.record_directive(segment, false);
                }
            }
            self.update_nested_opposite(kind, segment);
            None
        }
    }

    fn step_backtick(&mut self, pos: usize, hit: usize) -> usize {
        let bytes = self.line.as_bytes();
        if *self.code_ticks == 0 && is_backslash_escaped(bytes, hit) {
            self.push_outside(&self.line[pos..=hit]);
            return hit + 1;
        }
        let run = count_backtick_run(bytes, hit);
        self.push_outside(&self.line[pos..hit + run]);
        let next = hit + run;
        if *self.code_ticks == 0 {
            let map = self
                .last_ticks_by_len
                .get_or_insert_with(|| compute_last_backtick_runs_outside_comments(self.line));
            let closes_here = map.get(&run).is_some_and(|&last_start| last_start >= next);
            let closes_later = self
                .para_closing_runs
                .and_then(|m| m.get(&run))
                .is_some_and(|&last_line| last_line > self.line_idx);
            if closes_here || closes_later {
                *self.code_ticks = run;
            }
        } else if run == *self.code_ticks {
            *self.code_ticks = 0;
        }
        next
    }

    fn step_open_comment(
        &mut self,
        kind: MdxCommentKind,
        pos: usize,
        hit: usize,
        open_len: usize,
    ) -> Option<usize> {
        let body_start = hit + open_len;
        let found = match kind {
            MdxCommentKind::Jsx => find_jsx_comment_close(self.line, body_start),
            MdxCommentKind::Html => find_html_comment_close(self.line, body_start),
        };
        if let Some((body_end, close_end)) = found {
            if hit > pos {
                self.push_outside(&self.line[pos..hit]);
            }
            self.saw_closed_comment = true;
            self.record_directive(&self.line[body_start..body_end], true);
            return Some(close_end);
        }
        if self.is_atx {
            self.push_outside(&self.line[pos..]);
            return None;
        }
        if hit > pos {
            self.push_outside(&self.line[pos..hit]);
        }
        *self.active_kind = Some(kind);
        *self.nested_opposite = false;
        let tail = &self.line[body_start..];
        self.record_directive(tail, false);
        self.update_nested_opposite(kind, tail);
        None
    }

    fn run(mut self) -> LineCommentScanOutcome {
        let bytes = self.line.as_bytes();
        let mut pos = 0usize;

        while pos < bytes.len() {
            if let Some(kind) = *self.active_kind {
                let Some(next) = self.step_active_comment(kind, pos) else {
                    break;
                };
                pos = next;
                continue;
            }
            if *self.code_ticks == 0
                && let Some(end) =
                    skip_suppressed_at(self.suppressed_spans, &mut self.sup_idx, pos, pos)
            {
                let clamped = end.min(self.line.len());
                self.push_outside(&self.line[pos..clamped]);
                pos = clamped;
                continue;
            }
            let needle = if *self.code_ticks > 0 {
                memchr::memchr(b'`', &bytes[pos..])
            } else {
                memchr::memchr3(b'`', b'{', b'<', &bytes[pos..])
            };
            let Some(rel) = needle else {
                self.push_outside(&self.line[pos..]);
                break;
            };
            let hit = pos + rel;
            if *self.code_ticks == 0
                && let Some(end) =
                    skip_suppressed_at(self.suppressed_spans, &mut self.sup_idx, pos, hit)
            {
                let clamped = end.min(self.line.len());
                self.push_outside(&self.line[pos..clamped]);
                pos = clamped;
                continue;
            }
            match bytes[hit] {
                b'`' => pos = self.step_backtick(pos, hit),
                b'{' if !is_backslash_escaped(bytes, hit) && bytes[hit..].starts_with(b"{/*") => {
                    let Some(next) = self.step_open_comment(MdxCommentKind::Jsx, pos, hit, 3)
                    else {
                        break;
                    };
                    pos = next;
                }
                b'<' if !is_backslash_escaped(bytes, hit) && bytes[hit..].starts_with(b"<!--") => {
                    if let Some(next) = self.try_skip_degenerate_html_comment(pos, hit) {
                        pos = next;
                    } else if let Some(next) =
                        self.step_open_comment(MdxCommentKind::Html, pos, hit, 4)
                    {
                        pos = next;
                    } else {
                        break;
                    }
                }
                _ => {
                    self.push_outside(&self.line[pos..=hit]);
                    pos = hit + 1;
                }
            }
        }

        LineCommentScanOutcome {
            saw_closed_comment: self.saw_closed_comment,
            saw_non_ws_outside: self.saw_non_ws_outside,
            outside: self.outside.unwrap_or_default(),
            closed_directives: self.closed_directives,
            pending_directive: self.pending_directive,
            ended_in_comment: self.active_kind.is_some(),
        }
    }

    fn try_skip_degenerate_html_comment(&mut self, pos: usize, hit: usize) -> Option<usize> {
        let rest = &self.line.as_bytes()[hit..];
        let close_len = if rest.starts_with(b"<!-->") {
            5
        } else if rest.starts_with(b"<!--->") {
            6
        } else {
            return None;
        };
        if hit > pos {
            self.push_outside(&self.line[pos..hit]);
        }
        self.saw_closed_comment = true;
        Some(hit + close_len)
    }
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

fn find_html_comment_close(line: &str, from: usize) -> Option<(usize, usize)> {
    let rel = line[from..].find("-->")?;
    let end = from + rel;
    Some((end, end + 3))
}

fn compute_mdx_para_closing_runs(
    lines: &[&str],
    masks: &MarkdownLineMask,
    start_idx: usize,
) -> Option<HashMap<usize, usize>> {
    let base_bq = masks.bq_depths[start_idx];
    let mut runs = HashMap::new();
    let mut comment: Option<MdxCommentKind> = None;
    for (idx, &raw_line) in lines.iter().enumerate().skip(start_idx) {
        if masks.bq_depths[idx] != base_bq
            || masks.code_or_frontmatter[idx]
            || masks.atx_heading[idx]
            || masks.type6_html_block_id[idx] != 0
        {
            break;
        }
        let line = &raw_line[masks.bq_content_starts[idx]..];
        if comment.is_none() && line.trim().is_empty() {
            break;
        }
        record_backtick_runs_outside_comments(line, &mut comment, |run, _| {
            runs.insert(run, idx);
        });
    }
    (!runs.is_empty()).then_some(runs)
}

fn compute_last_backtick_runs_outside_comments(line: &str) -> HashMap<usize, usize> {
    let mut map = HashMap::new();
    let mut comment = None;
    record_backtick_runs_outside_comments(line, &mut comment, |run, start| {
        map.insert(run, start);
    });
    map
}

fn record_backtick_runs_outside_comments(
    line: &str,
    comment: &mut Option<MdxCommentKind>,
    mut on_run: impl FnMut(usize, usize),
) {
    let bytes = line.as_bytes();
    let mut pos = 0usize;
    while pos < bytes.len() {
        if let Some(kind) = *comment {
            let found = match kind {
                MdxCommentKind::Jsx => find_jsx_comment_close(line, pos),
                MdxCommentKind::Html => find_html_comment_close(line, pos),
            };
            let Some((_, close_end)) = found else {
                break;
            };
            *comment = None;
            pos = close_end;
            continue;
        }
        let Some(rel) = memchr::memchr3(b'`', b'{', b'<', &bytes[pos..]) else {
            break;
        };
        let hit = pos + rel;
        match bytes[hit] {
            b'`' => {
                if is_backslash_escaped(bytes, hit) {
                    pos = hit + 1;
                } else {
                    let run = count_backtick_run(bytes, hit);
                    on_run(run, hit);
                    pos = hit + run;
                }
            }
            b'{' if !is_backslash_escaped(bytes, hit) && bytes[hit..].starts_with(b"{/*") => {
                if let Some((_, close_end)) = find_jsx_comment_close(line, hit + 3) {
                    pos = close_end;
                } else {
                    *comment = Some(MdxCommentKind::Jsx);
                    break;
                }
            }
            b'<' if !is_backslash_escaped(bytes, hit) && bytes[hit..].starts_with(b"<!--") => {
                if bytes[hit..].starts_with(b"<!-->") {
                    pos = hit + 5;
                } else if bytes[hit..].starts_with(b"<!--->") {
                    pos = hit + 6;
                } else if let Some((_, close_end)) = find_html_comment_close(line, hit + 4) {
                    pos = close_end;
                } else {
                    *comment = Some(MdxCommentKind::Html);
                    break;
                }
            }
            _ => pos = hit + 1,
        }
    }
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

#[cfg(test)]
#[path = "../../tests/unit/scanner/mdx.rs"]
mod tests;
