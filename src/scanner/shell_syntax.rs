use std::collections::hash_map::RandomState;
use std::collections::{HashMap, VecDeque};
use std::hash::BuildHasher;

use memchr::{memchr, memchr2, memchr3};

use super::generic_strings::CommentSegmentList;
use super::shell_case::CmdPos;
pub(super) use super::shell_heredoc::at_shell_comment_start;
#[cfg(test)]
use super::shell_heredoc::match_shell_keyword;
use super::shell_heredoc::{
    HeredocParseStep, HeredocSpec, find_backtick_comment_close, is_shell_comment_boundary,
    push_escaped_char, push_utf8_char, start_shell_heredoc_operator,
};
use super::shell_scan::{LineContinuation, ShellFrame, ShellScanState};
use super::syntax_table::CommentKind;

const MAX_ARITH_LOOKAHEAD_FAILURES: u8 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LookaheadVerdict {
    Confirmed,
    RejectedFast,
    RejectedAfterScan,
}

#[derive(Debug, Default)]
pub(super) struct ArithHeredocLookahead {
    delim_last_line: Option<(RandomState, HashMap<u64, usize>)>,
    byte_budget: usize,
}

impl ArithHeredocLookahead {
    pub(super) const fn new() -> Self {
        Self {
            delim_last_line: None,
            byte_budget: 0,
        }
    }

    pub(super) const fn is_exhausted(&self) -> bool {
        self.delim_last_line.is_some() && self.byte_budget == 0
    }

    /// Confirms in amortized O(N) total bytes across a file whether tentative `<<` operators
    /// collected inside `$((` or `((` are genuine heredocs in a nested subshell (`$((cmd <<EOF
    /// ... EOF); ...)`) rather than arithmetic bit-shift operators (`$((a << b\n+ 1))`).
    pub(super) fn confirm_bucket(
        &mut self,
        lines: &[&str],
        line_idx: usize,
        bucket: &VecDeque<HeredocSpec>,
        paren_depth: usize,
    ) -> LookaheadVerdict {
        if line_idx + 1 >= lines.len() {
            return LookaheadVerdict::RejectedFast;
        }
        if self.delim_last_line.is_none() {
            let total_bytes = lines
                .iter()
                .map(|l| l.len().saturating_add(1))
                .fold(0usize, usize::saturating_add);
            self.byte_budget = total_bytes.saturating_mul(2).max(4_096);
            let hasher = RandomState::new();
            let index = build_arith_delim_index(lines, line_idx + 1, &hasher);
            self.delim_last_line = Some((hasher, index));
        }
        if self.byte_budget == 0 {
            return LookaheadVerdict::RejectedFast;
        }
        let Some((ref hasher, ref delim_index)) = self.delim_last_line else {
            return LookaheadVerdict::RejectedFast;
        };
        if bucket.iter().any(|spec| {
            let h = hasher.hash_one(spec.delimiter.as_slice());
            delim_index.get(&h).is_none_or(|&last| last <= line_idx)
        }) {
            return LookaheadVerdict::RejectedFast;
        }
        if scan_arith_heredoc_lookahead(
            lines,
            line_idx + 1,
            bucket,
            paren_depth,
            &mut self.byte_budget,
        ) {
            LookaheadVerdict::Confirmed
        } else {
            LookaheadVerdict::RejectedAfterScan
        }
    }
}

fn build_arith_delim_index(
    lines: &[&str],
    start_idx: usize,
    hasher: &RandomState,
) -> HashMap<u64, usize> {
    let mut map = HashMap::new();
    for (offset, &line) in lines[start_idx..].iter().enumerate() {
        let idx = start_idx + offset;
        let bytes = line.as_bytes();
        map.insert(hasher.hash_one(bytes), idx);
        let stripped = line.trim_start_matches('\t');
        if stripped.len() != line.len() {
            map.insert(hasher.hash_one(stripped.as_bytes()), idx);
        }
        if let Some(rp) = memchr(b')', bytes) {
            let prefix = &line[..rp];
            map.insert(hasher.hash_one(prefix.as_bytes()), idx);
            let stripped_prefix = prefix.trim_start_matches('\t');
            if stripped_prefix.len() != prefix.len() {
                map.insert(hasher.hash_one(stripped_prefix.as_bytes()), idx);
            }
        }
    }
    map
}

enum ArithCloseProbe {
    SingleClose,
    DoubleClose,
    Continue,
}

fn charge_lookahead_line(byte_budget: &mut usize, line: &str) -> bool {
    let cost = line.len().saturating_add(1);
    if *byte_budget < cost {
        *byte_budget = 0;
        return false;
    }
    *byte_budget -= cost;
    true
}

fn scan_arith_parens_on_line(bytes: &[u8], paren_depth: &mut usize) -> bool {
    let mut i = 0usize;
    while let Some(rel) = memchr2(b'(', b')', &bytes[i..]) {
        let hit = i + rel;
        if bytes[hit] == b'(' {
            *paren_depth = paren_depth.saturating_add(1);
        } else if *paren_depth > 0 {
            *paren_depth -= 1;
        } else if bytes.get(hit + 1) == Some(&b')') {
            return false;
        }
        i = hit + 1;
    }
    true
}

fn scan_arith_subshell_close_on_line(bytes: &[u8], paren_depth: &mut usize) -> ArithCloseProbe {
    let mut i = 0usize;
    while let Some(rel) = memchr3(b'#', b'(', b')', &bytes[i..]) {
        let hit = i + rel;
        match bytes[hit] {
            b'#' if hit == 0 || is_shell_comment_boundary(bytes[hit - 1]) => break,
            b'(' => *paren_depth = paren_depth.saturating_add(1),
            b')' => {
                if *paren_depth > 0 {
                    *paren_depth -= 1;
                } else if bytes.get(hit + 1) == Some(&b')') {
                    return ArithCloseProbe::DoubleClose;
                } else {
                    return ArithCloseProbe::SingleClose;
                }
            }
            _ => {}
        }
        i = hit + 1;
    }
    ArithCloseProbe::Continue
}

fn scan_arith_heredoc_lookahead(
    lines: &[&str],
    start_idx: usize,
    bucket: &VecDeque<HeredocSpec>,
    mut paren_depth: usize,
    byte_budget: &mut usize,
) -> bool {
    let mut cur = 0usize;
    let mut saw_inline_single_close = false;
    let mut body_done_idx = start_idx;
    for (offset, &next_line) in lines[start_idx..].iter().enumerate() {
        if !charge_lookahead_line(byte_budget, next_line) {
            return false;
        }
        let spec = &bucket[cur];
        let candidate = if spec.strip_tabs {
            next_line.trim_start_matches('\t')
        } else {
            next_line
        };
        let delim = spec.delimiter.as_slice();
        if candidate.as_bytes() == delim {
            cur += 1;
            if cur == bucket.len() {
                body_done_idx = start_idx + offset + 1;
                break;
            }
            continue;
        }
        if candidate.as_bytes().starts_with(delim)
            && candidate.as_bytes().get(delim.len()) == Some(&b')')
        {
            if candidate.as_bytes().get(delim.len() + 1) == Some(&b')') && paren_depth == 0 {
                return false;
            }
            cur += 1;
            if cur == bucket.len() {
                saw_inline_single_close = true;
                body_done_idx = start_idx + offset + 1;
                break;
            }
            continue;
        }
        if !scan_arith_parens_on_line(next_line.as_bytes(), &mut paren_depth) {
            return false;
        }
    }
    if cur < bucket.len() {
        return false;
    }
    if saw_inline_single_close {
        return true;
    }
    for &next_line in &lines[body_done_idx..] {
        if !charge_lookahead_line(byte_budget, next_line) {
            return false;
        }
        match scan_arith_subshell_close_on_line(next_line.as_bytes(), &mut paren_depth) {
            ArithCloseProbe::SingleClose => return true,
            ArithCloseProbe::DoubleClose => return false,
            ArithCloseProbe::Continue => {}
        }
    }
    false
}

impl ShellScanState {
    pub(super) fn resolve_tentative_arith_heredocs(&mut self, lines: &[&str], line_idx: usize) {
        let Some(top) = self.stack.last().copied() else {
            return;
        };
        let (is_arith_subst, paren_depth, failed_lookaheads) = match top {
            ShellFrame::ArithSubst {
                paren_depth,
                failed_lookaheads,
                ..
            } => (true, paren_depth, failed_lookaheads),
            ShellFrame::StandaloneArith {
                paren_depth,
                failed_lookaheads,
            } => (false, paren_depth, failed_lookaheads),
            _ => return,
        };
        let arith_depth = self.stack.len();
        if self
            .pending_heredocs
            .last()
            .is_none_or(|(depth, _)| *depth != arith_depth)
        {
            return;
        }
        if failed_lookaheads >= MAX_ARITH_LOOKAHEAD_FAILURES || self.arith_lookahead.is_exhausted()
        {
            self.pending_heredocs.pop();
            return;
        }
        let verdict =
            self.pending_heredocs
                .last()
                .map_or(LookaheadVerdict::RejectedFast, |(_, bucket)| {
                    self.arith_lookahead
                        .confirm_bucket(lines, line_idx, bucket, paren_depth)
                });
        match verdict {
            LookaheadVerdict::Confirmed => {
                if is_arith_subst {
                    if let Some(frame) = self.stack.last_mut() {
                        *frame = ShellFrame::CmdSubst {
                            paren_depth: paren_depth.saturating_add(1),
                            cmd_pos: CmdPos::Start,
                        };
                    }
                } else {
                    self.stack.pop();
                    if let Some(ShellFrame::CmdSubst {
                        paren_depth: outer_pd,
                        ..
                    }) = self.stack.last_mut()
                    {
                        *outer_pd = outer_pd.saturating_add(paren_depth.saturating_add(2));
                    }
                    self.rescope_pending_to_current(arith_depth);
                }
            }
            LookaheadVerdict::RejectedAfterScan => {
                if let Some(
                    ShellFrame::ArithSubst {
                        failed_lookaheads: fails,
                        ..
                    }
                    | ShellFrame::StandaloneArith {
                        failed_lookaheads: fails,
                        ..
                    },
                ) = self.stack.last_mut()
                {
                    *fails = fails.saturating_add(1);
                }
                self.pending_heredocs.pop();
            }
            LookaheadVerdict::RejectedFast => {
                self.pending_heredocs.pop();
            }
        }
    }
    pub(super) fn step_param_exp(
        &mut self,
        line: &str,
        pos: usize,
        in_double_quote: bool,
        out: &mut String,
    ) -> usize {
        let bytes = line.as_bytes();
        let b = bytes[pos];
        if b == b'\\' {
            if pos + 1 == bytes.len() {
                self.line_cont = LineContinuation::Command {
                    prev_was_boundary: false,
                };
            }
            return push_escaped_char(line, pos, out);
        }
        if b == b'}' {
            out.push('}');
            self.stack.pop();
            return pos + 1;
        }
        if b == b'"' {
            out.push('"');
            self.push_frame(ShellFrame::DoubleQuote {
                in_backtick_dq: false,
            });
            return pos + 1;
        }
        if b == b'`' {
            out.push('`');
            self.push_frame(ShellFrame::Backtick {
                in_double_quote,
                escaped_close: false,
                cmd_pos: CmdPos::Start,
            });
            return pos + 1;
        }
        if b == b'$' {
            if let Some(next) = self.try_open_dollar_expansion(bytes, pos, in_double_quote, out) {
                return next;
            }
            if !in_double_quote && bytes.get(pos + 1) == Some(&b'\'') {
                out.push_str("$'");
                self.push_frame(ShellFrame::AnsiCQuote);
                return pos + 2;
            }
            out.push('$');
            return pos + 1;
        }
        if b == b'\'' && !in_double_quote {
            out.push('\'');
            self.push_frame(ShellFrame::SingleQuote);
            return pos + 1;
        }
        push_utf8_char(line, pos, out)
    }

    pub(super) fn step_arith<'a>(
        &mut self,
        line: &'a str,
        pos: usize,
        continued_boundary: Option<bool>,
        out: &mut String,
        segments: &mut CommentSegmentList<'a>,
    ) -> Option<usize> {
        let bytes = line.as_bytes();
        let b = bytes[pos];
        if b == b')' {
            return Some(self.close_arith_paren(bytes, pos, out));
        }
        if !b.is_ascii_whitespace()
            && let Some(ShellFrame::ArithSubst { empty, .. }) = self.stack.last_mut()
        {
            *empty = false;
        }
        if b == b'\\' {
            if pos + 1 == bytes.len() {
                let prev_was_boundary = if pos == 0 {
                    continued_boundary.unwrap_or(true)
                } else {
                    is_shell_comment_boundary(bytes[pos - 1])
                };
                self.line_cont = LineContinuation::Command { prev_was_boundary };
            }
            return Some(push_escaped_char(line, pos, out));
        }
        // `#` is never a valid standalone arithmetic operator; at a shell comment boundary inside
        // `((` or `$((` it begins a real shell comment (e.g. nested subshell `((cmd # ...)`),
        // while `16#ff` / `$#` lack a comment boundary and stay arithmetic.
        if b == b'#' && at_shell_comment_start(bytes, pos, continued_boundary) {
            segments.push((&line[pos..], None, CommentKind::Line));
            return None;
        }
        if b == b'"' {
            out.push('"');
            self.push_frame(ShellFrame::DoubleQuote {
                in_backtick_dq: false,
            });
            return Some(pos + 1);
        }
        if b == b'\'' {
            out.push('\'');
            self.push_frame(ShellFrame::SingleQuote);
            return Some(pos + 1);
        }
        if b == b'`' {
            out.push('`');
            self.push_frame(ShellFrame::Backtick {
                in_double_quote: false,
                escaped_close: false,
                cmd_pos: CmdPos::Start,
            });
            return Some(pos + 1);
        }
        if b == b'$' {
            if let Some(next) = self.try_open_dollar_expansion(bytes, pos, false, out) {
                return Some(next);
            }
            if bytes.get(pos + 1) == Some(&b'\'') {
                out.push_str("$'");
                self.push_frame(ShellFrame::AnsiCQuote);
                return Some(pos + 2);
            }
            out.push('$');
            return Some(pos + 1);
        }
        if bytes[pos..].starts_with(b"<<") && bytes.get(pos + 2) != Some(&b'<') {
            let step = start_shell_heredoc_operator(line, pos, self.in_backtick());
            if step != HeredocParseStep::NotHeredoc {
                let scope_depth = self.stack.len();
                return Some(self.apply_heredoc_step_at_depth(line, pos, step, scope_depth, out));
            }
        }
        if b == b'(' {
            out.push('(');
            match self.stack.last_mut() {
                Some(
                    ShellFrame::ArithSubst { paren_depth, .. }
                    | ShellFrame::StandaloneArith { paren_depth, .. },
                ) => *paren_depth = paren_depth.saturating_add(1),
                _ => unreachable!(),
            }
            return Some(pos + 1);
        }
        Some(push_utf8_char(line, pos, out))
    }

    fn close_arith_paren(&mut self, bytes: &[u8], pos: usize, out: &mut String) -> usize {
        match self.stack.last_mut() {
            Some(
                ShellFrame::ArithSubst { paren_depth, .. }
                | ShellFrame::StandaloneArith { paren_depth, .. },
            ) if *paren_depth > 0 => {
                *paren_depth -= 1;
                out.push(')');
                pos + 1
            }
            Some(ShellFrame::StandaloneArith { .. }) => {
                if bytes.get(pos + 1) == Some(&b')') {
                    self.pop_subst_frame();
                    out.push_str("))");
                    pos + 2
                } else {
                    // Single `)` at inner depth 0 proves `((` was a nested subshell `((cmd) ...)`,
                    // not an arithmetic command `(( ... ))`.
                    let old_depth = self.stack.len();
                    self.stack.pop();
                    self.rescope_pending_to_current(old_depth);
                    out.push(')');
                    pos + 1
                }
            }
            Some(ShellFrame::ArithSubst { empty, .. }) => {
                if bytes.get(pos + 1) == Some(&b')') {
                    self.pop_subst_frame();
                    out.push_str("))");
                    pos + 2
                } else {
                    // `$((cmd) ...)` closes the inner subshell and continues as `$( ... )`;
                    // empty `$(() { ... })` is a zsh anonymous function starting a command body.
                    let cmd_pos = if *empty { CmdPos::Start } else { CmdPos::Args };
                    if let Some(top) = self.stack.last_mut() {
                        *top = ShellFrame::CmdSubst {
                            paren_depth: 0,
                            cmd_pos,
                        };
                    }
                    out.push(')');
                    pos + 1
                }
            }
            _ => unreachable!(),
        }
    }

    pub(super) fn step_command_backslash(
        &mut self,
        line: &str,
        pos: usize,
        continued_boundary: Option<bool>,
        out: &mut String,
    ) -> usize {
        let bytes = line.as_bytes();
        if pos + 1 == bytes.len() {
            let prev_was_boundary = if pos == 0 {
                continued_boundary.unwrap_or(true)
            } else {
                is_shell_comment_boundary(bytes[pos - 1])
            };
            self.line_cont = LineContinuation::Command { prev_was_boundary };
            out.push('\\');
            return bytes.len();
        }
        if let Some(ShellFrame::Backtick {
            in_double_quote,
            escaped_close,
            ..
        }) = self.stack.last().copied()
        {
            if bytes[pos + 1] == b'`' {
                out.push_str("\\`");
                if escaped_close {
                    self.pop_subst_frame();
                } else {
                    self.note_word_token_part();
                    self.push_frame(ShellFrame::Backtick {
                        in_double_quote: false,
                        escaped_close: true,
                        cmd_pos: CmdPos::Start,
                    });
                }
                return pos + 2;
            }
            if in_double_quote && bytes[pos + 1] == b'"' {
                self.note_word_token_part();
                out.push_str("\\\"");
                self.push_frame(ShellFrame::DoubleQuote {
                    in_backtick_dq: true,
                });
                return pos + 2;
            }
        }
        self.note_word_token_part();
        push_escaped_char(line, pos, out)
    }

    pub(super) fn step_command_comment<'a>(
        &mut self,
        line: &'a str,
        pos: usize,
        out: &mut String,
        segments: &mut CommentSegmentList<'a>,
    ) -> Option<usize> {
        if let Some(ShellFrame::Backtick { escaped_close, .. }) = self.stack.last().copied()
            && let Some((close_pos, close_len, closes_outer)) =
                find_backtick_comment_close(line.as_bytes(), pos + 1, escaped_close)
        {
            segments.push((&line[pos..close_pos], None, CommentKind::Line));
            out.push_str(&line[close_pos..close_pos + close_len]);
            self.pop_subst_frame();
            if closes_outer
                && matches!(
                    self.stack.last(),
                    Some(ShellFrame::Backtick {
                        escaped_close: false,
                        ..
                    })
                )
            {
                self.pop_subst_frame();
            }
            return Some(close_pos + close_len);
        }
        segments.push((&line[pos..], None, CommentKind::Line));
        None
    }

    pub(super) fn step_command_backtick(&mut self, pos: usize, out: &mut String) -> usize {
        out.push('`');
        match self.stack.last().copied() {
            Some(ShellFrame::Backtick {
                escaped_close: false,
                ..
            }) => {
                self.pop_subst_frame();
            }
            Some(ShellFrame::Backtick {
                escaped_close: true,
                ..
            }) => {
                self.pop_subst_frame();
                if matches!(
                    self.stack.last(),
                    Some(ShellFrame::Backtick {
                        escaped_close: false,
                        ..
                    })
                ) {
                    self.pop_subst_frame();
                }
            }
            _ => {
                self.note_word_token_part();
                self.push_frame(ShellFrame::Backtick {
                    in_double_quote: false,
                    escaped_close: false,
                    cmd_pos: CmdPos::Start,
                });
            }
        }
        pos + 1
    }
}

#[cfg(test)]
#[path = "../../tests/unit/scanner/shell_syntax.rs"]
mod tests;
