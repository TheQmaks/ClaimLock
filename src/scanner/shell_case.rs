use super::shell_heredoc::{HeredocParseStep, match_shell_keyword, start_shell_heredoc_operator};
use super::shell_scan::{ShellFrame, ShellScanState};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CmdPos {
    Start,
    FirstWord,
    AfterFirstWord,
    ExpectFuncName,
    FuncNameWord,
    AfterFuncName,
    AfterCoproc,
    EmptyParenOpen,
    Args,
}

impl CmdPos {
    pub(super) const fn is_cmd_start(self) -> bool {
        matches!(
            self,
            Self::Start | Self::EmptyParenOpen | Self::AfterFuncName | Self::AfterCoproc
        )
    }

    pub(super) const fn on_whitespace(self) -> Self {
        match self {
            Self::FirstWord => Self::AfterFirstWord,
            Self::FuncNameWord => Self::AfterFuncName,
            other => other,
        }
    }

    pub(super) const fn on_word(self) -> Self {
        match self {
            Self::Start | Self::EmptyParenOpen => Self::FirstWord,
            Self::ExpectFuncName | Self::AfterCoproc => Self::FuncNameWord,
            Self::AfterFirstWord | Self::AfterFuncName => Self::Args,
            other => other,
        }
    }

    pub(super) const fn on_open_paren(self) -> Self {
        match self {
            Self::Start
            | Self::FirstWord
            | Self::AfterFirstWord
            | Self::FuncNameWord
            | Self::AfterFuncName => Self::EmptyParenOpen,
            _ => Self::Start,
        }
    }

    pub(super) const fn on_close_inner_paren(self) -> Self {
        match self {
            Self::EmptyParenOpen => Self::Start,
            _ => Self::Args,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CasePhase {
    ExpectIn {
        saw_word: bool,
    },
    InPattern {
        leading_paren: bool,
        extglob_depth: usize,
        has_pattern: bool,
    },
    InBody {
        paren_depth: usize,
        cmd_pos: CmdPos,
    },
}

impl ShellScanState {
    pub(super) fn try_step_case_or_subst_syntax(
        &mut self,
        line: &str,
        pos: usize,
        continued_boundary: Option<bool>,
        out: &mut String,
    ) -> Option<usize> {
        if let Some(ShellFrame::Case(phase)) = self.stack.last().copied() {
            return self.try_step_case_frame(line, pos, continued_boundary, phase, out);
        }
        if let Some(ShellFrame::CmdSubst {
            paren_depth,
            cmd_pos,
        }) = self.stack.last().copied()
        {
            return self.try_step_cmd_subst_frame(
                line,
                pos,
                continued_boundary,
                paren_depth,
                cmd_pos,
                out,
            );
        }
        None
    }

    fn try_step_cmd_subst_frame(
        &mut self,
        line: &str,
        pos: usize,
        continued_boundary: Option<bool>,
        paren_depth: usize,
        cmd_pos: CmdPos,
        out: &mut String,
    ) -> Option<usize> {
        let bytes = line.as_bytes();
        let b = bytes[pos];
        if bytes[pos..].starts_with(b"<<") && bytes.get(pos + 2) != Some(&b'<') {
            let step = start_shell_heredoc_operator(line, pos, self.in_backtick());
            if step != HeredocParseStep::NotHeredoc {
                let scope_depth = self.stack.len();
                return Some(self.apply_heredoc_step_at_depth(line, pos, step, scope_depth, out));
            }
        }
        if b == b'(' {
            if let Some(ShellFrame::CmdSubst {
                paren_depth: pd,
                cmd_pos: cp,
            }) = self.stack.last_mut()
            {
                *pd = pd.saturating_add(1);
                *cp = cp.on_open_paren();
            }
            out.push('(');
            return Some(pos + 1);
        }
        if b == b')' {
            if paren_depth > 0 {
                if let Some(ShellFrame::CmdSubst {
                    paren_depth: pd,
                    cmd_pos: cp,
                }) = self.stack.last_mut()
                {
                    *pd -= 1;
                    *cp = cp.on_close_inner_paren();
                }
            } else {
                self.pop_subst_frame();
            }
            out.push(')');
            return Some(pos + 1);
        }
        if cmd_pos.is_cmd_start() {
            return self.try_step_cmd_start_keyword(line, pos, continued_boundary, out);
        }
        None
    }

    fn try_step_case_frame(
        &mut self,
        line: &str,
        pos: usize,
        continued_boundary: Option<bool>,
        phase: CasePhase,
        out: &mut String,
    ) -> Option<usize> {
        let bytes = line.as_bytes();
        let b = bytes[pos];
        match phase {
            CasePhase::ExpectIn { saw_word } => {
                if saw_word && match_shell_keyword(bytes, pos, b"in", continued_boundary) {
                    if let Some(top) = self.stack.last_mut() {
                        *top = ShellFrame::Case(CasePhase::InPattern {
                            leading_paren: false,
                            extglob_depth: 0,
                            has_pattern: false,
                        });
                    }
                    out.push_str("in");
                    return Some(pos + 2);
                }
                if b == b')' {
                    self.stack.pop();
                    return Some(self.close_enclosing_cmd_subst(pos, out));
                }
                None
            }
            CasePhase::InPattern {
                leading_paren,
                extglob_depth,
                has_pattern,
            } => self.try_step_case_pattern(
                bytes,
                pos,
                continued_boundary,
                (leading_paren, extglob_depth, has_pattern),
                out,
            ),
            CasePhase::InBody {
                paren_depth,
                cmd_pos,
            } => self.try_step_case_body(line, pos, continued_boundary, paren_depth, cmd_pos, out),
        }
    }

    fn try_step_case_pattern(
        &mut self,
        bytes: &[u8],
        pos: usize,
        continued_boundary: Option<bool>,
        (leading_paren, extglob_depth, has_pattern): (bool, usize, bool),
        out: &mut String,
    ) -> Option<usize> {
        let b = bytes[pos];
        if !leading_paren
            && extglob_depth == 0
            && !has_pattern
            && match_shell_keyword(bytes, pos, b"esac", continued_boundary)
        {
            self.stack.pop();
            self.set_cmd_pos(CmdPos::Args);
            out.push_str("esac");
            return Some(pos + 4);
        }
        if b == b'(' {
            if let Some(ShellFrame::Case(CasePhase::InPattern {
                leading_paren: lp,
                extglob_depth: ed,
                ..
            })) = self.stack.last_mut()
            {
                if !*lp && !has_pattern && *ed == 0 {
                    *lp = true;
                } else {
                    *ed = ed.saturating_add(1);
                }
            }
            out.push('(');
            return Some(pos + 1);
        }
        if b == b')' {
            if extglob_depth > 0 {
                if let Some(ShellFrame::Case(CasePhase::InPattern {
                    extglob_depth: ed, ..
                })) = self.stack.last_mut()
                {
                    *ed -= 1;
                }
            } else if let Some(top) = self.stack.last_mut() {
                *top = ShellFrame::Case(CasePhase::InBody {
                    paren_depth: 0,
                    cmd_pos: CmdPos::Start,
                });
            }
            out.push(')');
            return Some(pos + 1);
        }
        None
    }

    fn try_step_case_body(
        &mut self,
        line: &str,
        pos: usize,
        continued_boundary: Option<bool>,
        paren_depth: usize,
        cmd_pos: CmdPos,
        out: &mut String,
    ) -> Option<usize> {
        let bytes = line.as_bytes();
        let b = bytes[pos];
        if paren_depth == 0 && b == b';' {
            let term_len = if bytes[pos..].starts_with(b";;&") {
                3
            } else if bytes[pos..].starts_with(b";;") || bytes[pos..].starts_with(b";&") {
                2
            } else {
                0
            };
            if term_len > 0 {
                if let Some(top) = self.stack.last_mut() {
                    *top = ShellFrame::Case(CasePhase::InPattern {
                        leading_paren: false,
                        extglob_depth: 0,
                        has_pattern: false,
                    });
                }
                out.push_str(&line[pos..pos + term_len]);
                return Some(pos + term_len);
            }
        }
        if bytes[pos..].starts_with(b"<<") && bytes.get(pos + 2) != Some(&b'<') {
            let step = start_shell_heredoc_operator(line, pos, self.in_backtick());
            if step != HeredocParseStep::NotHeredoc {
                let scope_depth = self.stack.len();
                return Some(self.apply_heredoc_step_at_depth(line, pos, step, scope_depth, out));
            }
        }
        if b == b'(' {
            if let Some(ShellFrame::Case(CasePhase::InBody {
                paren_depth: pd,
                cmd_pos: cp,
            })) = self.stack.last_mut()
            {
                *pd = pd.saturating_add(1);
                *cp = cp.on_open_paren();
            }
            out.push('(');
            return Some(pos + 1);
        }
        if b == b')' {
            if paren_depth > 0 {
                if let Some(ShellFrame::Case(CasePhase::InBody {
                    paren_depth: pd,
                    cmd_pos: cp,
                })) = self.stack.last_mut()
                {
                    *pd -= 1;
                    *cp = cp.on_close_inner_paren();
                }
                out.push(')');
                return Some(pos + 1);
            }
            self.stack.pop();
            return Some(self.close_enclosing_cmd_subst(pos, out));
        }
        if paren_depth == 0
            && cmd_pos.is_cmd_start()
            && match_shell_keyword(bytes, pos, b"esac", continued_boundary)
        {
            self.stack.pop();
            self.set_cmd_pos(CmdPos::Args);
            out.push_str("esac");
            return Some(pos + 4);
        }
        if cmd_pos.is_cmd_start() {
            return self.try_step_cmd_start_keyword(line, pos, continued_boundary, out);
        }
        None
    }

    fn close_enclosing_cmd_subst(&mut self, pos: usize, out: &mut String) -> usize {
        if let Some(ShellFrame::CmdSubst {
            paren_depth,
            cmd_pos,
        }) = self.stack.last_mut()
        {
            if *paren_depth > 0 {
                *paren_depth -= 1;
                *cmd_pos = CmdPos::Args;
            } else {
                self.pop_subst_frame();
            }
        }
        out.push(')');
        pos + 1
    }

    fn try_step_cmd_start_keyword(
        &mut self,
        line: &str,
        pos: usize,
        continued_boundary: Option<bool>,
        out: &mut String,
    ) -> Option<usize> {
        const PREFIX_KEYWORDS: &[&[u8]] = &[
            b"then", b"do", b"else", b"elif", b"if", b"while", b"until", b"{", b"!",
        ];
        let bytes = line.as_bytes();
        if self.in_cmd_subst() && match_shell_keyword(bytes, pos, b"case", continued_boundary) {
            self.set_cmd_pos(CmdPos::Args);
            self.push_frame(ShellFrame::Case(CasePhase::ExpectIn { saw_word: false }));
            out.push_str("case");
            return Some(pos + 4);
        }
        if match_shell_keyword(bytes, pos, b"function", continued_boundary) {
            self.set_cmd_pos(CmdPos::ExpectFuncName);
            out.push_str("function");
            return Some(pos + 8);
        }
        if match_shell_keyword(bytes, pos, b"coproc", continued_boundary) {
            self.set_cmd_pos(CmdPos::AfterCoproc);
            out.push_str("coproc");
            return Some(pos + 6);
        }
        if match_shell_keyword(bytes, pos, b"time", continued_boundary) {
            let mut end = pos + 4;
            let ws_end = end
                + bytes[end..]
                    .iter()
                    .take_while(|&&b| matches!(b, b' ' | b'\t'))
                    .count();
            if ws_end > end && match_shell_keyword(bytes, ws_end, b"-p", None) {
                end = ws_end + 2;
            }
            self.set_cmd_pos(CmdPos::Start);
            out.push_str(&line[pos..end]);
            return Some(end);
        }
        for &kw in PREFIX_KEYWORDS {
            if match_shell_keyword(bytes, pos, kw, continued_boundary) {
                self.set_cmd_pos(CmdPos::Start);
                out.push_str(&line[pos..pos + kw.len()]);
                return Some(pos + kw.len());
            }
        }
        None
    }
}

#[cfg(test)]
#[path = "../../tests/unit/scanner/shell_case.rs"]
mod tests;
