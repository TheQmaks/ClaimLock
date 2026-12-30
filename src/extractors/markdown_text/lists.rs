use std::collections::HashMap;
use std::sync::Arc;

use super::html_scan::HtmlLexState;
use super::line_cursor::{
    HtmlBlockKind, LineCursor, detect_yaml_frontmatter_end, line_closes_html_block,
};
use super::para_inline::{compute_para_closing_runs, scan_para_inline_chunk};
use super::{ParaCommentScan, scan_html_comments_on_line_with_para};

const MAX_MD_CONTAINER_DEPTH: usize = 128;

#[derive(Debug)]
pub(crate) struct MarkdownLineMask {
    pub(crate) code_or_frontmatter: Vec<bool>,
    pub(crate) fenced_open_line: Vec<Option<usize>>,
    pub(crate) in_raw_html_block: Vec<bool>,
    pub(crate) type6_html_block_id: Vec<usize>,
    pub(crate) inside_html_comment: Vec<bool>,
    pub(crate) type2_comment_open_out: Vec<bool>,
    pub(crate) atx_heading: Vec<bool>,
    pub(crate) bq_depths: Vec<usize>,
    pub(crate) bq_content_starts: Vec<usize>,
    pub(crate) code_ticks_in: Vec<usize>,
    pub(crate) para_closing_runs: Vec<Option<Arc<HashMap<usize, usize>>>>,
    pub(crate) suppressed_spans: Vec<Vec<(usize, usize)>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ContainerKind {
    Root,
    Blockquote,
    ListItem {
        rel_content_col: usize,
        empty_pending: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LineCtx {
    BlankOrStart,
    IndentedCode,
    Paragraph,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HtmlCommentState {
    Closed,
    Open { is_type2: bool },
}

struct ContainerFrame {
    kind: ContainerKind,
    active_fence: Option<(char, usize, usize, usize)>,
    active_html_block: Option<HtmlBlockKind>,
    type6_id: usize,
    type6_lex: HtmlLexState,
    line_ctx: LineCtx,
    html_comment: HtmlCommentState,
    active_code_ticks: usize,
    para_closing_runs: Option<Arc<HashMap<usize, usize>>>,
}

impl ContainerFrame {
    const fn new(kind: ContainerKind) -> Self {
        Self {
            kind,
            active_fence: None,
            active_html_block: None,
            type6_id: 0,
            type6_lex: HtmlLexState::new(false),
            line_ctx: LineCtx::BlankOrStart,
            html_comment: HtmlCommentState::Closed,
            active_code_ticks: 0,
            para_closing_runs: None,
        }
    }

    fn reset_for_child_container(&mut self) {
        self.line_ctx = LineCtx::BlankOrStart;
        self.active_code_ticks = 0;
        self.para_closing_runs = None;
    }

    fn set_non_paragraph_ctx(&mut self, ctx: LineCtx) {
        self.line_ctx = ctx;
        self.active_code_ticks = 0;
        self.para_closing_runs = None;
    }
}

struct MaskScanState {
    stack: Vec<ContainerFrame>,
    blank_run_settled: bool,
    next_type6_id: usize,
    para_inline_scanned_until: usize,
}

impl MaskScanState {
    fn new() -> Self {
        Self {
            stack: vec![ContainerFrame::new(ContainerKind::Root)],
            blank_run_settled: false,
            next_type6_id: 1,
            para_inline_scanned_until: 0,
        }
    }

    fn top(&self) -> Option<&ContainerFrame> {
        self.stack.last()
    }

    fn top_mut(&mut self) -> Option<&mut ContainerFrame> {
        self.stack.last_mut()
    }

    fn match_existing_containers<'a>(
        &mut self,
        raw_line: &'a str,
    ) -> (usize, usize, LineCursor<'a>, bool) {
        let mut cursor = LineCursor::from_raw(raw_line);
        if cursor.is_blank() {
            // Once a blank line pops any Blockquote or empty_pending ListItem frames, the
            // remaining ListItem-only stack cannot change on consecutive blank lines.
            if self.blank_run_settled {
                return (0, 0, cursor, false);
            }
            let mut matched_len = 1usize;
            for frame in &self.stack[1..] {
                match frame.kind {
                    ContainerKind::Blockquote => break,
                    ContainerKind::ListItem { empty_pending, .. } => {
                        if empty_pending {
                            break;
                        }
                        matched_len += 1;
                    }
                    ContainerKind::Root => unreachable!(),
                }
            }
            if matched_len < self.stack.len() {
                self.stack.truncate(matched_len);
            }
            self.blank_run_settled = true;
            return (0, 0, cursor, false);
        }

        self.blank_run_settled = false;
        let mut bq_depth = 0usize;
        let mut last_bq_byte_pos = 0usize;
        let mut matched_len = 1usize;

        for idx in 1..self.stack.len() {
            match self.stack[idx].kind {
                ContainerKind::Blockquote => {
                    if cursor.try_strip_bq_marker() {
                        bq_depth += 1;
                        last_bq_byte_pos = cursor.byte_pos;
                        matched_len += 1;
                    } else {
                        break;
                    }
                }
                ContainerKind::ListItem {
                    rel_content_col, ..
                } => {
                    if cursor.peek_ws_cols() >= rel_content_col {
                        cursor.consume_ws_cols(rel_content_col);
                        if let ContainerKind::ListItem { empty_pending, .. } =
                            &mut self.stack[idx].kind
                        {
                            *empty_pending = false;
                        }
                        matched_len += 1;
                    } else {
                        break;
                    }
                }
                ContainerKind::Root => unreachable!(),
            }
        }

        let mut is_lazy = false;
        if matched_len < self.stack.len() {
            let can_lazy = self.top().is_some_and(|f| {
                f.line_ctx == LineCtx::Paragraph
                    && f.active_fence.is_none()
                    && f.active_html_block.is_none()
                    && !matches!(f.html_comment, HtmlCommentState::Open { is_type2: true })
            });
            if can_lazy && !cursor.is_paragraph_interrupting(false) {
                is_lazy = true;
                bq_depth = self
                    .stack
                    .iter()
                    .filter(|f| matches!(f.kind, ContainerKind::Blockquote))
                    .count();
            } else {
                self.stack.truncate(matched_len);
            }
        }

        (bq_depth, last_bq_byte_pos, cursor, is_lazy)
    }

    fn scan_line(
        &mut self,
        lines: &[&str],
        idx: usize,
        raw_line: &str,
        bom_len: usize,
        mask: &mut MarkdownLineMask,
    ) {
        let (mut bq_depth, mut last_bq_byte_pos, mut cursor, is_lazy) =
            self.match_existing_containers(raw_line);

        if cursor.is_blank() {
            if let Some(frame) = self.top_mut() {
                if matches!(
                    frame.html_comment,
                    HtmlCommentState::Open { is_type2: true }
                ) {
                    mask.in_raw_html_block[idx] = true;
                    mask.inside_html_comment[idx] = true;
                    frame.set_non_paragraph_ctx(LineCtx::Other);
                } else {
                    frame.html_comment = HtmlCommentState::Closed;
                    if frame.active_html_block == Some(HtmlBlockKind::Type6) {
                        frame.active_html_block = None;
                    }
                    if frame.active_fence.is_some() || frame.active_html_block.is_some() {
                        mask.code_or_frontmatter[idx] = true;
                    }
                    frame.set_non_paragraph_ctx(LineCtx::BlankOrStart);
                }
            }
        } else if !self.consume_open_leaf_block(lines, cursor, last_bq_byte_pos, mask, idx, is_lazy)
        {
            if is_lazy {
                self.scan_paragraph_or_comment_line(lines, idx, cursor, last_bq_byte_pos, mask);
            } else {
                self.scan_containers_and_leaf(
                    lines,
                    idx,
                    &mut cursor,
                    &mut bq_depth,
                    &mut last_bq_byte_pos,
                    mask,
                );
            }
        }

        mask.bq_depths[idx] = bq_depth;
        mask.bq_content_starts[idx] = bom_len + last_bq_byte_pos;
        mask.type2_comment_open_out[idx] = self
            .top()
            .is_some_and(|f| matches!(f.html_comment, HtmlCommentState::Open { is_type2: true }));
    }

    fn consume_open_leaf_block(
        &mut self,
        lines: &[&str],
        cursor: LineCursor<'_>,
        last_bq_byte_pos: usize,
        mask: &mut MarkdownLineMask,
        idx: usize,
        is_lazy: bool,
    ) -> bool {
        let Some(frame) = self.top_mut() else {
            return false;
        };
        if frame.active_html_block == Some(HtmlBlockKind::Type6) {
            mask.in_raw_html_block[idx] = true;
            mask.type6_html_block_id[idx] = frame.type6_id;
            mask.inside_html_comment[idx] = frame.type6_lex.is_in_comment();
            frame.type6_lex.scan_line(cursor.rest, |_| {}, |_| {});
            frame.set_non_paragraph_ctx(LineCtx::Other);
            return true;
        }
        if let HtmlCommentState::Open { is_type2 } = frame.html_comment {
            if !is_type2 && cursor.is_paragraph_interrupting(!is_lazy) {
                frame.html_comment = HtmlCommentState::Closed;
                return false;
            }
            mask.inside_html_comment[idx] = true;
            if is_type2 {
                mask.in_raw_html_block[idx] = true;
                // CommonMark §4.6: Type 2 HTML blocks end on the first line containing `-->`.
                let still_open = !cursor.rest.contains("-->");
                frame.html_comment = if still_open {
                    HtmlCommentState::Open { is_type2: true }
                } else {
                    HtmlCommentState::Closed
                };
                let next_ctx = if still_open {
                    LineCtx::Other
                } else {
                    LineCtx::BlankOrStart
                };
                frame.set_non_paragraph_ctx(next_ctx);
                return true;
            }
            // Inline (`is_type2 == false`) comment continuing inside a paragraph:
            // resume paragraph-context scanning so a code span opened after `-->` tracks ticks.
            self.scan_paragraph_or_comment_line(lines, idx, cursor, last_bq_byte_pos, mask);
            return true;
        }
        if let Some((fence_ch, fence_len, max_indent, open_idx)) = frame.active_fence {
            mask.code_or_frontmatter[idx] = true;
            let next_ctx = if cursor.is_closing_fence(fence_ch, fence_len, max_indent) {
                mask.fenced_open_line[idx] = Some(open_idx);
                frame.active_fence = None;
                LineCtx::BlankOrStart
            } else {
                LineCtx::Other
            };
            frame.set_non_paragraph_ctx(next_ctx);
            return true;
        }
        if let Some(kind) = frame.active_html_block {
            mask.code_or_frontmatter[idx] = true;
            let next_ctx = if line_closes_html_block(cursor.rest, kind) {
                frame.active_html_block = None;
                LineCtx::BlankOrStart
            } else {
                LineCtx::Other
            };
            frame.set_non_paragraph_ctx(next_ctx);
            return true;
        }
        false
    }

    fn scan_containers_and_leaf(
        &mut self,
        lines: &[&str],
        idx: usize,
        cursor: &mut LineCursor<'_>,
        bq_depth: &mut usize,
        last_bq_byte_pos: &mut usize,
        mask: &mut MarkdownLineMask,
    ) {
        loop {
            let Some(frame) = self.top() else {
                return;
            };
            let indent = cursor.peek_ws_cols();
            let can_indented_code = matches!(
                frame.line_ctx,
                LineCtx::BlankOrStart | LineCtx::IndentedCode
            );
            let in_para = frame.line_ctx == LineCtx::Paragraph;

            if indent >= 4 {
                if can_indented_code {
                    mask.code_or_frontmatter[idx] = true;
                    if let Some(f) = self.top_mut() {
                        f.set_non_paragraph_ctx(LineCtx::IndentedCode);
                    }
                    return;
                }
                break;
            }

            match self.step_container_or_leaf(
                idx,
                cursor,
                in_para,
                bq_depth,
                last_bq_byte_pos,
                mask,
            ) {
                StepOutcome::Continue => {}
                StepOutcome::Done => return,
                StepOutcome::Paragraph => break,
            }
        }

        self.scan_paragraph_or_comment_line(lines, idx, *cursor, *last_bq_byte_pos, mask);
    }

    fn step_container_or_leaf(
        &mut self,
        idx: usize,
        cursor: &mut LineCursor<'_>,
        in_para: bool,
        bq_depth: &mut usize,
        last_bq_byte_pos: &mut usize,
        mask: &mut MarkdownLineMask,
    ) -> StepOutcome {
        let can_push = self.stack.len() <= MAX_MD_CONTAINER_DEPTH;
        if can_push && cursor.try_strip_bq_marker() {
            *bq_depth += 1;
            *last_bq_byte_pos = cursor.byte_pos;
            if let Some(f) = self.top_mut() {
                f.reset_for_child_container();
            }
            self.stack
                .push(ContainerFrame::new(ContainerKind::Blockquote));
            return if cursor.is_blank() {
                StepOutcome::Done
            } else {
                StepOutcome::Continue
            };
        }

        if let Some((fence_ch, fence_len)) = cursor.parse_opening_fence(3) {
            mask.code_or_frontmatter[idx] = true;
            if let Some(f) = self.top_mut() {
                f.active_fence = Some((fence_ch, fence_len, 3, idx));
                f.set_non_paragraph_ctx(LineCtx::Other);
            }
            return StepOutcome::Done;
        }

        if (in_para && cursor.is_setext_underline(3)) || cursor.is_thematic_break(3) {
            if let Some(f) = self.top_mut() {
                f.set_non_paragraph_ctx(LineCtx::BlankOrStart);
            }
            return StepOutcome::Done;
        }

        if cursor.parse_atx_heading(3).is_some() {
            mask.atx_heading[idx] = true;
            if let Some(f) = self.top_mut() {
                f.set_non_paragraph_ctx(LineCtx::BlankOrStart);
            }
            return StepOutcome::Done;
        }

        if let Some((kind, after_open)) = cursor.parse_html_block_open(3) {
            mask.code_or_frontmatter[idx] = true;
            if let Some(f) = self.top_mut() {
                let next_ctx = if line_closes_html_block(after_open, kind) {
                    LineCtx::BlankOrStart
                } else {
                    f.active_html_block = Some(kind);
                    LineCtx::Other
                };
                f.set_non_paragraph_ctx(next_ctx);
            }
            return StepOutcome::Done;
        }

        if cursor.is_type6_html_block_open(3) {
            mask.in_raw_html_block[idx] = true;
            let block_id = self.next_type6_id;
            self.next_type6_id += 1;
            mask.type6_html_block_id[idx] = block_id;
            if let Some(f) = self.top_mut() {
                f.active_html_block = Some(HtmlBlockKind::Type6);
                f.type6_id = block_id;
                f.type6_lex = HtmlLexState::new(false);
                f.type6_lex.scan_line(cursor.rest, |_| {}, |_| {});
                f.set_non_paragraph_ctx(LineCtx::Other);
            }
            return StepOutcome::Done;
        }

        if can_push
            && let Some(marker) = cursor.strip_list_marker()
            && (!in_para || (!marker.is_empty && marker.ordered_num.is_none_or(|n| n == 1)))
        {
            return self.push_list_item(idx, cursor, &marker, mask);
        }

        StepOutcome::Paragraph
    }

    fn push_list_item<'a>(
        &mut self,
        idx: usize,
        cursor: &mut LineCursor<'a>,
        marker: &super::line_cursor::ListMarkerInfo<'a>,
        mask: &mut MarkdownLineMask,
    ) -> StepOutcome {
        cursor.advance_list_marker(marker);
        if let Some(f) = self.top_mut() {
            f.reset_for_child_container();
        }
        self.stack
            .push(ContainerFrame::new(ContainerKind::ListItem {
                rel_content_col: marker.rel_content_col,
                empty_pending: marker.is_empty,
            }));
        if marker.starts_indented_code {
            mask.code_or_frontmatter[idx] = true;
            if let Some(f) = self.top_mut() {
                f.set_non_paragraph_ctx(LineCtx::IndentedCode);
            }
            return StepOutcome::Done;
        }
        if marker.is_empty {
            StepOutcome::Done
        } else {
            StepOutcome::Continue
        }
    }

    fn container_kinds(&self) -> Vec<ContainerKind> {
        self.stack.iter().map(|f| f.kind).collect()
    }

    fn try_open_type2_html_block(
        &mut self,
        idx: usize,
        cursor: LineCursor<'_>,
        comment_open_in: bool,
        mask: &mut MarkdownLineMask,
    ) -> bool {
        let Some(frame) = self.top() else {
            return false;
        };
        if comment_open_in
            || frame.active_code_ticks != 0
            || !cursor
                .strip_up_to_indent(3)
                .is_some_and(|rest| rest.starts_with("<!--"))
        {
            return false;
        }
        mask.in_raw_html_block[idx] = true;
        let closes_here = cursor.rest.contains("-->");
        if let Some(f) = self.top_mut() {
            f.active_code_ticks = 0;
            f.para_closing_runs = None;
            if closes_here {
                f.html_comment = HtmlCommentState::Closed;
                f.set_non_paragraph_ctx(LineCtx::BlankOrStart);
            } else {
                f.html_comment = HtmlCommentState::Open { is_type2: true };
                f.set_non_paragraph_ctx(LineCtx::Other);
            }
        }
        true
    }

    fn scan_paragraph_or_comment_line(
        &mut self,
        lines: &[&str],
        idx: usize,
        cursor: LineCursor<'_>,
        last_bq_byte_pos: usize,
        mask: &mut MarkdownLineMask,
    ) {
        let Some(frame) = self.top() else {
            return;
        };
        let comment_open_in = matches!(frame.html_comment, HtmlCommentState::Open { .. });
        // CommonMark §4.6 Type 2 HTML block (`<!--` at indent <= 3): interrupts any open
        // paragraph, and its entire closing line is raw HTML ending at EOL even if trailing text
        // or another unclosed `<!--` follows `-->`.
        if self.try_open_type2_html_block(idx, cursor, comment_open_in, mask) {
            return;
        }
        let rel_offset = cursor.byte_pos.saturating_sub(last_bq_byte_pos);
        if !comment_open_in && idx >= self.para_inline_scanned_until {
            let containers = self.container_kinds();
            self.para_inline_scanned_until = scan_para_inline_chunk(
                &containers,
                lines,
                idx,
                cursor.rest,
                rel_offset,
                &mut mask.suppressed_spans,
            );
        }
        let Some(frame) = self.top() else {
            return;
        };

        let needs_backtick_scan = comment_open_in
            || frame.active_code_ticks > 0
            || cursor.rest.contains("<!--")
            || cursor.rest.contains('`');
        if !needs_backtick_scan {
            if let Some(f) = self.top_mut() {
                f.line_ctx = LineCtx::Paragraph;
            }
            return;
        }

        if frame.para_closing_runs.is_none() && cursor.rest.contains('`') {
            let containers = self.container_kinds();
            let runs = compute_para_closing_runs(&containers, lines, idx, cursor.rest);
            if let Some(f) = self.top_mut() {
                f.para_closing_runs = runs;
            }
        }

        let Some(frame) = self.top_mut() else {
            return;
        };
        mask.code_ticks_in[idx] = frame.active_code_ticks;
        if let Some(ref runs) = frame.para_closing_runs {
            mask.para_closing_runs[idx] = Some(Arc::clone(runs));
        }

        let mut comment_open = comment_open_in;
        scan_html_comments_on_line_with_para(
            cursor.rest,
            &mut ParaCommentScan {
                line_idx: idx,
                respect_inline_code: true,
                in_html_comment: &mut comment_open,
                code_ticks: &mut frame.active_code_ticks,
                para_closing_runs: frame.para_closing_runs.as_deref(),
                suppressed_spans: &mask.suppressed_spans[idx],
                suppressed_offset: rel_offset,
            },
            |_| {},
            |_| {},
        );

        if comment_open {
            frame.html_comment = HtmlCommentState::Open { is_type2: false };
            frame.line_ctx = LineCtx::Paragraph;
            frame.active_code_ticks = 0;
        } else {
            frame.html_comment = HtmlCommentState::Closed;
            frame.line_ctx = LineCtx::Paragraph;
        }
    }
}

#[derive(Clone, Copy)]
enum StepOutcome {
    Continue,
    Done,
    Paragraph,
}

/// Computes per-line structural exclusions for Markdown files:
/// YAML frontmatter, interleaved `CommonMark` blockquotes (`> ...`) and lists (`-`, `*`, `+`, `1.`),
/// fenced/indented code blocks, Setext/thematic breaks, Types 1–6 raw HTML blocks,
/// multiline HTML comment spans, and paragraph-scoped multiline inline code/HTML/link spans.
pub(crate) fn scan_markdown_line_mask(lines: &[&str]) -> MarkdownLineMask {
    let mut mask = MarkdownLineMask {
        code_or_frontmatter: vec![false; lines.len()],
        fenced_open_line: vec![None; lines.len()],
        in_raw_html_block: vec![false; lines.len()],
        type6_html_block_id: vec![0; lines.len()],
        inside_html_comment: vec![false; lines.len()],
        type2_comment_open_out: vec![false; lines.len()],
        atx_heading: vec![false; lines.len()],
        bq_depths: vec![0; lines.len()],
        bq_content_starts: vec![0; lines.len()],
        code_ticks_in: vec![0; lines.len()],
        para_closing_runs: vec![None; lines.len()],
        suppressed_spans: vec![Vec::new(); lines.len()],
    };

    let start_idx = detect_yaml_frontmatter_end(lines).map_or(0, |end| {
        for flag in &mut mask.code_or_frontmatter[..=end] {
            *flag = true;
        }
        end + 1
    });

    let mut state = MaskScanState::new();
    for (idx, &line) in lines.iter().enumerate().skip(start_idx) {
        let (bom_len, raw_line) = if idx == 0 {
            match line.strip_prefix('\u{FEFF}') {
                Some(stripped) => ('\u{FEFF}'.len_utf8(), stripped),
                None => (0, line),
            }
        } else {
            (0, line)
        };
        state.scan_line(lines, idx, raw_line, bom_len, &mut mask);
    }

    mask
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/markdown_text/lists.rs"]
mod tests;
