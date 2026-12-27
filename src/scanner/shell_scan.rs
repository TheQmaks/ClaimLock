use std::collections::VecDeque;

use memchr::{memchr, memchr2};

use super::generic_strings::CommentSegmentList;
use super::shell_case::{CasePhase, CmdPos};
#[cfg(test)]
use super::shell_heredoc::parse_shell_heredoc_operator;
use super::shell_heredoc::{
    HeredocParseStep, HeredocSpec, PartialHeredoc, continue_shell_heredoc_operator,
    is_shell_standalone_arith_open, push_escaped_char, push_utf8_char,
    start_shell_heredoc_operator,
};
use super::shell_syntax::{ArithHeredocLookahead, at_shell_comment_start};

const MAX_SHELL_NESTING: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
struct PendingHeredoc {
    spec: HeredocSpec,
    scope_depth: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ShellFrame {
    DoubleQuote {
        in_backtick_dq: bool,
    },
    SingleQuote,
    AnsiCQuote,
    CmdSubst {
        paren_depth: usize,
        cmd_pos: CmdPos,
    },
    Backtick {
        in_double_quote: bool,
        escaped_close: bool,
        cmd_pos: CmdPos,
    },
    ParamExp {
        in_double_quote: bool,
    },
    ArithSubst {
        paren_depth: usize,
        failed_lookaheads: u8,
        empty: bool,
    },
    StandaloneArith {
        paren_depth: usize,
        failed_lookaheads: u8,
    },
    Case(CasePhase),
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) enum LineContinuation {
    #[default]
    None,
    Command {
        prev_was_boundary: bool,
    },
    Heredoc {
        partial: PartialHeredoc,
        scope_depth: usize,
    },
}

#[derive(Debug, Default)]
pub(super) struct ShellScanState {
    active_heredoc: Option<PendingHeredoc>,
    /// Pending heredocs grouped by strictly increasing `scope_depth` so inner substitutions
    /// (`$(... <<INNER)`) activate FIFO before enclosing outer heredocs in O(1) amortized time.
    pub(super) pending_heredocs: Vec<(usize, VecDeque<HeredocSpec>)>,
    pub(super) stack: Vec<ShellFrame>,
    pub(super) line_cont: LineContinuation,
    pub(super) arith_lookahead: ArithHeredocLookahead,
}

enum HeredocLineOutcome {
    NotInHeredoc,
    ConsumedWholeLine,
    ResumeAt(usize),
}

impl ShellScanState {
    pub(super) const fn new() -> Self {
        Self {
            active_heredoc: None,
            pending_heredocs: Vec::new(),
            stack: Vec::new(),
            line_cont: LineContinuation::None,
            arith_lookahead: ArithHeredocLookahead::new(),
        }
    }

    pub(super) fn extract_line_segments<'a>(
        &mut self,
        line: &'a str,
    ) -> (String, CommentSegmentList<'a>) {
        let single = [line];
        self.extract_line_segments_in_lines(&single, 0)
    }

    pub(super) fn extract_line_segments_in_lines<'a>(
        &mut self,
        lines: &[&'a str],
        line_idx: usize,
    ) -> (String, CommentSegmentList<'a>) {
        let line = lines[line_idx];
        let bytes = line.as_bytes();
        let mut pos = 0usize;
        let mut code_outside = String::new();
        let mut segments: CommentSegmentList<'a> = Vec::new();
        let mut continued_boundary: Option<bool> = None;

        match self.step_active_heredoc_line(line, &mut code_outside) {
            HeredocLineOutcome::ConsumedWholeLine => return (line.to_owned(), Vec::new()),
            HeredocLineOutcome::ResumeAt(resume_pos) => pos = resume_pos,
            HeredocLineOutcome::NotInHeredoc => match std::mem::take(&mut self.line_cont) {
                LineContinuation::None => self.set_cmd_pos(CmdPos::Start),
                LineContinuation::Command { prev_was_boundary } => {
                    continued_boundary = Some(prev_was_boundary);
                }
                LineContinuation::Heredoc {
                    partial,
                    scope_depth,
                } => {
                    pos = self.apply_heredoc_step_at_depth(
                        line,
                        0,
                        continue_shell_heredoc_operator(line, partial),
                        scope_depth,
                        &mut code_outside,
                    );
                }
            },
        }

        while pos < bytes.len() {
            match self.stack.last().copied() {
                Some(ShellFrame::SingleQuote) => {
                    pos = self.step_single_quote(line, pos, &mut code_outside);
                }
                Some(ShellFrame::AnsiCQuote) => {
                    pos = self.step_ansi_c_quote(line, pos, &mut code_outside);
                }
                Some(ShellFrame::DoubleQuote { in_backtick_dq }) => {
                    pos = self.step_double_quote(line, pos, in_backtick_dq, &mut code_outside);
                }
                Some(ShellFrame::ParamExp { in_double_quote }) => {
                    pos = self.step_param_exp(line, pos, in_double_quote, &mut code_outside);
                }
                Some(ShellFrame::ArithSubst { .. } | ShellFrame::StandaloneArith { .. }) => {
                    let Some(next) = self.step_arith(
                        line,
                        pos,
                        continued_boundary,
                        &mut code_outside,
                        &mut segments,
                    ) else {
                        break;
                    };
                    pos = next;
                }
                Some(
                    ShellFrame::CmdSubst { .. } | ShellFrame::Backtick { .. } | ShellFrame::Case(_),
                )
                | None => {
                    let Some(next) = self.step_command(
                        line,
                        pos,
                        continued_boundary,
                        &mut code_outside,
                        &mut segments,
                    ) else {
                        break;
                    };
                    pos = next;
                }
            }
        }

        self.maybe_activate_pending_heredoc(lines, line_idx);

        (code_outside, segments)
    }

    fn maybe_activate_pending_heredoc(&mut self, lines: &[&str], line_idx: usize) {
        if self.active_heredoc.is_some()
            || self.pending_heredocs.is_empty()
            || self.line_cont != LineContinuation::None
        {
            return;
        }
        self.resolve_tentative_arith_heredocs(lines, line_idx);
        let current_scope = self.enclosing_subst_depth();
        if !self.has_blocking_frame_above(current_scope) {
            self.advance_next_heredoc();
        }
    }

    fn has_blocking_frame_above(&self, scope_depth: usize) -> bool {
        self.stack[scope_depth..].iter().any(|f| {
            matches!(
                f,
                ShellFrame::DoubleQuote { .. }
                    | ShellFrame::SingleQuote
                    | ShellFrame::AnsiCQuote
                    | ShellFrame::ParamExp { .. }
                    | ShellFrame::ArithSubst { .. }
                    | ShellFrame::StandaloneArith { .. }
            )
        })
    }

    fn step_active_heredoc_line(
        &mut self,
        line: &str,
        code_outside: &mut String,
    ) -> HeredocLineOutcome {
        let Some(ref active) = self.active_heredoc else {
            return HeredocLineOutcome::NotInHeredoc;
        };
        let candidate = if active.spec.strip_tabs {
            line.trim_start_matches('\t')
        } else {
            line
        };
        let delim = active.spec.delimiter.as_slice();
        if candidate.as_bytes() == delim {
            self.advance_next_heredoc();
            return HeredocLineOutcome::ConsumedWholeLine;
        }
        if active.scope_depth > 0
            && self.stack.len() == active.scope_depth
            && candidate.as_bytes().starts_with(delim)
        {
            let after_delim = (line.len() - candidate.len()) + delim.len();
            if self.heredoc_closer_matches(&line.as_bytes()[after_delim..]) {
                self.active_heredoc = None;
                code_outside.push_str(&line[..after_delim]);
                return HeredocLineOutcome::ResumeAt(after_delim);
            }
        }
        HeredocLineOutcome::ConsumedWholeLine
    }

    fn heredoc_closer_matches(&self, rest: &[u8]) -> bool {
        match self.stack.last().copied() {
            Some(ShellFrame::CmdSubst { .. }) => rest.starts_with(b")"),
            Some(ShellFrame::Backtick {
                escaped_close: false,
                ..
            }) => rest.starts_with(b"`"),
            Some(ShellFrame::Backtick {
                escaped_close: true,
                ..
            }) => rest.starts_with(b"\\`") || rest.starts_with(b"`"),
            _ => false,
        }
    }

    fn advance_next_heredoc(&mut self) {
        let current_scope = self.enclosing_subst_depth();
        let Some((scope_depth, queue)) = self.pending_heredocs.last_mut() else {
            self.active_heredoc = None;
            return;
        };
        if *scope_depth != current_scope {
            self.active_heredoc = None;
            return;
        }
        self.active_heredoc = queue.pop_front().map(|spec| PendingHeredoc {
            spec,
            scope_depth: current_scope,
        });
        if queue.is_empty() {
            self.pending_heredocs.pop();
        }
    }

    pub(super) fn push_frame(&mut self, frame: ShellFrame) {
        if self.stack.len() < MAX_SHELL_NESTING {
            self.stack.push(frame);
        }
    }

    pub(super) fn in_backtick(&self) -> bool {
        self.stack
            .iter()
            .any(|f| matches!(f, ShellFrame::Backtick { .. }))
    }

    fn enclosing_subst_depth(&self) -> usize {
        self.stack
            .iter()
            .rposition(|f| matches!(f, ShellFrame::CmdSubst { .. } | ShellFrame::Backtick { .. }))
            .map_or(0, |idx| idx + 1)
    }

    pub(super) fn in_cmd_subst(&self) -> bool {
        self.stack
            .iter()
            .any(|f| matches!(f, ShellFrame::CmdSubst { .. }))
    }

    pub(super) fn pop_subst_frame(&mut self) {
        self.stack.pop();
        let depth = self.stack.len();
        // `scope_depth` is strictly increasing across buckets, so inner heredocs sit at the back
        // and pop in O(1) amortized time.
        while self
            .pending_heredocs
            .last()
            .is_some_and(|(scope_depth, _)| *scope_depth > depth)
        {
            self.pending_heredocs.pop();
        }
    }

    pub(super) fn rescope_pending_to_current(&mut self, old_depth: usize) {
        let target_depth = self.enclosing_subst_depth();
        if self
            .pending_heredocs
            .last()
            .is_some_and(|(depth, _)| *depth == old_depth)
            && let Some((_, moved)) = self.pending_heredocs.pop()
        {
            for spec in moved {
                self.queue_pending_heredoc(spec, target_depth);
            }
        }
    }

    fn queue_pending_heredoc(&mut self, spec: HeredocSpec, scope_depth: usize) {
        if let Some((_, queue)) = self
            .pending_heredocs
            .last_mut()
            .filter(|(depth, _)| *depth == scope_depth)
        {
            queue.push_back(spec);
        } else {
            let mut queue = VecDeque::new();
            queue.push_back(spec);
            self.pending_heredocs.push((scope_depth, queue));
        }
    }

    pub(super) fn note_word_token_part(&mut self) {
        match self.stack.last_mut() {
            Some(
                ShellFrame::CmdSubst { cmd_pos, .. }
                | ShellFrame::Backtick { cmd_pos, .. }
                | ShellFrame::Case(CasePhase::InBody { cmd_pos, .. }),
            ) => *cmd_pos = cmd_pos.on_word(),
            Some(ShellFrame::Case(CasePhase::ExpectIn { saw_word })) => *saw_word = true,
            Some(ShellFrame::Case(CasePhase::InPattern { has_pattern, .. })) => *has_pattern = true,
            _ => {}
        }
    }

    pub(super) fn note_whitespace(&mut self) {
        if let Some(
            ShellFrame::CmdSubst { cmd_pos, .. }
            | ShellFrame::Backtick { cmd_pos, .. }
            | ShellFrame::Case(CasePhase::InBody { cmd_pos, .. }),
        ) = self.stack.last_mut()
        {
            *cmd_pos = cmd_pos.on_whitespace();
        }
    }

    pub(super) fn set_cmd_pos(&mut self, value: CmdPos) {
        if let Some(
            ShellFrame::CmdSubst { cmd_pos, .. }
            | ShellFrame::Backtick { cmd_pos, .. }
            | ShellFrame::Case(CasePhase::InBody { cmd_pos, .. }),
        ) = self.stack.last_mut()
        {
            *cmd_pos = value;
        }
    }

    pub(super) fn apply_heredoc_step_at_depth(
        &mut self,
        line: &str,
        start: usize,
        step: HeredocParseStep,
        scope_depth: usize,
        out: &mut String,
    ) -> usize {
        match step {
            HeredocParseStep::Complete(spec, end_pos) => {
                self.queue_pending_heredoc(spec, scope_depth);
                out.push_str(&line[start..end_pos]);
                end_pos
            }
            HeredocParseStep::Continued(partial) => {
                self.line_cont = LineContinuation::Heredoc {
                    partial,
                    scope_depth,
                };
                out.push_str(&line[start..]);
                line.len()
            }
            HeredocParseStep::NotHeredoc => start,
        }
    }

    fn step_single_quote(&mut self, line: &str, pos: usize, out: &mut String) -> usize {
        let bytes = line.as_bytes();
        if let Some(rel) = memchr(b'\'', &bytes[pos..]) {
            let end = pos + rel + 1;
            out.push_str(&line[pos..end]);
            self.stack.pop();
            end
        } else {
            out.push_str(&line[pos..]);
            bytes.len()
        }
    }

    fn step_ansi_c_quote(&mut self, line: &str, mut pos: usize, out: &mut String) -> usize {
        let bytes = line.as_bytes();
        while pos < bytes.len() {
            let Some(rel) = memchr2(b'\\', b'\'', &bytes[pos..]) else {
                out.push_str(&line[pos..]);
                return bytes.len();
            };
            let hit = pos + rel;
            out.push_str(&line[pos..hit]);
            if bytes[hit] == b'\\' {
                pos = push_escaped_char(line, hit, out);
            } else {
                out.push('\'');
                self.stack.pop();
                return hit + 1;
            }
        }
        bytes.len()
    }

    fn step_double_quote(
        &mut self,
        line: &str,
        mut pos: usize,
        in_backtick_dq: bool,
        out: &mut String,
    ) -> usize {
        let bytes = line.as_bytes();
        while pos < bytes.len() {
            let Some(rel) = bytes[pos..]
                .iter()
                .position(|&b| matches!(b, b'\\' | b'"' | b'$' | b'`'))
            else {
                out.push_str(&line[pos..]);
                return bytes.len();
            };
            let hit = pos + rel;
            out.push_str(&line[pos..hit]);
            match bytes[hit] {
                b'\\' => {
                    if let Some(closed_next) =
                        self.step_double_quote_backslash(line, hit, in_backtick_dq, out)
                    {
                        return closed_next;
                    }
                    pos = push_escaped_char(line, hit, out);
                }
                b'"' if !in_backtick_dq => {
                    out.push('"');
                    self.stack.pop();
                    return hit + 1;
                }
                b'"' => {
                    out.push('"');
                    pos = hit + 1;
                }
                b'`' if !in_backtick_dq => {
                    out.push('`');
                    self.push_frame(ShellFrame::Backtick {
                        in_double_quote: true,
                        escaped_close: false,
                        cmd_pos: CmdPos::Start,
                    });
                    return hit + 1;
                }
                b'`' => {
                    out.push('`');
                    pos = hit + 1;
                }
                b'$' => {
                    if let Some(next) = self.try_open_dollar_expansion(bytes, hit, true, out) {
                        return next;
                    }
                    out.push('$');
                    pos = hit + 1;
                }
                _ => unreachable!(),
            }
        }
        bytes.len()
    }

    fn step_double_quote_backslash(
        &mut self,
        line: &str,
        hit: usize,
        in_backtick_dq: bool,
        out: &mut String,
    ) -> Option<usize> {
        if !in_backtick_dq {
            return None;
        }
        let tail = &line.as_bytes()[hit..];
        if tail.starts_with(b"\\`") {
            out.push_str("\\`");
            self.push_frame(ShellFrame::Backtick {
                in_double_quote: true,
                escaped_close: true,
                cmd_pos: CmdPos::Start,
            });
            return Some(hit + 2);
        }
        let bs = tail.iter().take_while(|&&b| b == b'\\').count();
        if bs % 2 == 1 && tail.get(bs) == Some(&b'"') {
            out.push_str(&line[hit..=hit + bs]);
            if bs % 4 == 1 {
                self.stack.pop();
            }
            return Some(hit + bs + 1);
        }
        if bs >= 2 {
            out.push_str(&line[hit..hit + bs]);
            return Some(hit + bs);
        }
        None
    }

    fn step_command<'a>(
        &mut self,
        line: &'a str,
        pos: usize,
        continued_boundary: Option<bool>,
        out: &mut String,
        segments: &mut CommentSegmentList<'a>,
    ) -> Option<usize> {
        let bytes = line.as_bytes();
        let b = bytes[pos];
        if b.is_ascii_whitespace() {
            self.note_whitespace();
            out.push(char::from(b));
            return Some(pos + 1);
        }
        if b == b'\\' {
            return Some(self.step_command_backslash(line, pos, continued_boundary, out));
        }
        if b == b'#' && at_shell_comment_start(bytes, pos, continued_boundary) {
            return self.step_command_comment(line, pos, out, segments);
        }
        if b == b'`' {
            return Some(self.step_command_backtick(pos, out));
        }
        if let Some(next) = self.try_step_quote_or_dollar(line, pos, out) {
            return Some(next);
        }
        if bytes[pos..].starts_with(b"((") && is_shell_standalone_arith_open(bytes, pos) {
            self.note_word_token_part();
            out.push_str("((");
            self.push_frame(ShellFrame::StandaloneArith {
                paren_depth: 0,
                failed_lookaheads: 0,
            });
            return Some(pos + 2);
        }
        if bytes[pos..].starts_with(b"<<") && bytes.get(pos + 2) != Some(&b'<') {
            let step = start_shell_heredoc_operator(line, pos, self.in_backtick());
            if step != HeredocParseStep::NotHeredoc {
                let scope_depth = self.enclosing_subst_depth();
                return Some(self.apply_heredoc_step_at_depth(line, pos, step, scope_depth, out));
            }
        }
        if let Some(next) = self.try_step_case_or_subst_syntax(line, pos, continued_boundary, out) {
            return Some(next);
        }
        if matches!(b, b';' | b'&' | b'|') {
            self.set_cmd_pos(CmdPos::Start);
            out.push(char::from(b));
            return Some(pos + 1);
        }
        self.note_word_token_part();
        Some(push_utf8_char(line, pos, out))
    }

    fn try_step_quote_or_dollar(
        &mut self,
        line: &str,
        pos: usize,
        out: &mut String,
    ) -> Option<usize> {
        let bytes = line.as_bytes();
        match bytes[pos] {
            b'$' => {
                self.note_word_token_part();
                if let Some(next) = self.try_open_dollar_expansion(bytes, pos, false, out) {
                    return Some(next);
                }
                if bytes.get(pos + 1) == Some(&b'\'') {
                    out.push_str("$'");
                    self.push_frame(ShellFrame::AnsiCQuote);
                    return Some(pos + 2);
                }
                out.push('$');
                Some(pos + 1)
            }
            b'"' => {
                self.note_word_token_part();
                out.push('"');
                self.push_frame(ShellFrame::DoubleQuote {
                    in_backtick_dq: false,
                });
                Some(pos + 1)
            }
            b'\'' => {
                self.note_word_token_part();
                out.push('\'');
                self.push_frame(ShellFrame::SingleQuote);
                Some(pos + 1)
            }
            _ => None,
        }
    }

    pub(super) fn try_open_dollar_expansion(
        &mut self,
        bytes: &[u8],
        pos: usize,
        in_double_quote: bool,
        out: &mut String,
    ) -> Option<usize> {
        if self.stack.len() >= MAX_SHELL_NESTING {
            return None;
        }
        if bytes[pos..].starts_with(b"$((") {
            out.push_str("$((");
            self.stack.push(ShellFrame::ArithSubst {
                paren_depth: 0,
                failed_lookaheads: 0,
                empty: true,
            });
            Some(pos + 3)
        } else if bytes[pos..].starts_with(b"$(") {
            out.push_str("$(");
            self.stack.push(ShellFrame::CmdSubst {
                paren_depth: 0,
                cmd_pos: CmdPos::Start,
            });
            Some(pos + 2)
        } else if bytes[pos..].starts_with(b"${") {
            out.push_str("${");
            self.stack.push(ShellFrame::ParamExp { in_double_quote });
            Some(pos + 2)
        } else {
            None
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/scanner/shell_scan.rs"]
mod tests;
