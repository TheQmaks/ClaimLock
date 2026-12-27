use memchr::{memchr, memchr2, memchr3};

use super::multiline_scan::ActiveMultiline;

const MAX_INTERP_DEPTH: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CSharpVerbatimKind {
    Plain,
    Interpolated,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CSharpStringStep {
    Closed(usize),
    InterpOpen(usize),
    Unclosed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct CSharpRawOpen {
    pub(super) quote_count: usize,
    pub(super) dollar_count: usize,
    pub(super) next_pos: usize,
}

/// Classifies C# verbatim string prefixes (`@"..."` vs interpolated `$@"..."` / `@$"..."`)
/// immediately preceding `bytes[pos] == b'"'`.
pub(super) fn csharp_verbatim_kind(bytes: &[u8], pos: usize) -> Option<CSharpVerbatimKind> {
    let is_word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    if pos >= 2
        && ((bytes[pos - 2] == b'$' && bytes[pos - 1] == b'@')
            || (bytes[pos - 2] == b'@' && bytes[pos - 1] == b'$'))
        && (pos == 2 || !is_word(bytes[pos - 3]))
    {
        return Some(CSharpVerbatimKind::Interpolated);
    }
    if pos >= 1
        && bytes[pos - 1] == b'@'
        && (pos == 1 || !(is_word(bytes[pos - 2]) || bytes[pos - 2] == b'$'))
    {
        return Some(CSharpVerbatimKind::Plain);
    }
    None
}

/// Matches a C# 11 raw string literal opener (`$*"{3,}`) at `bytes[pos] == b'"'`,
/// consuming all opening quotes in O(1) amortized time.
pub(super) fn try_open_csharp_raw_string(
    line: &str,
    pos: usize,
    out: &mut String,
) -> Option<CSharpRawOpen> {
    let bytes = line.as_bytes();
    let quote_count = bytes[pos..].iter().take_while(|&&b| b == b'"').count();
    if quote_count < 3 {
        return None;
    }
    let dollar_count = bytes[..pos]
        .iter()
        .rev()
        .take_while(|&&b| b == b'$')
        .count();
    let next_pos = pos + quote_count;
    out.push_str(&line[pos..next_pos]);
    Some(CSharpRawOpen {
        quote_count,
        dollar_count,
        next_pos,
    })
}

/// Returns `true` when `bytes[pos] == b'"'` is preceded by a standalone regular C# interpolation
/// prefix (`$"..."`), excluding verbatim (`$@"`, `@$"`) and multi-dollar raw (`$$"""`) forms.
pub(super) fn is_csharp_regular_interp(bytes: &[u8], pos: usize) -> bool {
    let is_word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    pos >= 1
        && bytes[pos - 1] == b'$'
        && (pos == 1 || !(is_word(bytes[pos - 2]) || matches!(bytes[pos - 2], b'@' | b'$')))
}

/// Opens any C#-specific double-quoted string literal (`@"..."`, `$@"..."`, `@$"..."`,
/// `$*"""..."""`, or `$"..."`) at `bytes[pos] == b'"'`.
pub(super) fn try_open_csharp_double_quote(
    line: &str,
    pos: usize,
    out: &mut String,
) -> Option<(ActiveMultiline, usize)> {
    let bytes = line.as_bytes();
    if let Some(kind) = csharp_verbatim_kind(bytes, pos) {
        let mode = match kind {
            CSharpVerbatimKind::Plain => ActiveMultiline::DoubleQuoteDoubled,
            CSharpVerbatimKind::Interpolated => ActiveMultiline::CSharpVerbatimInterp,
        };
        out.push('"');
        return Some((mode, pos + 1));
    }
    if let Some(raw) = try_open_csharp_raw_string(line, pos, out) {
        return Some((
            ActiveMultiline::CSharpRaw {
                quote_count: raw.quote_count,
                dollar_count: raw.dollar_count,
            },
            raw.next_pos,
        ));
    }
    if is_csharp_regular_interp(bytes, pos) {
        out.push('"');
        return Some((ActiveMultiline::CSharpInterp, pos + 1));
    }
    None
}

/// Strictly O(N) scanner for C# regular interpolated strings (`$"..."`), honoring backslash
/// escapes (`\"`, `\\`, ...), `{{` escaped braces, and pausing on `{` interpolation opens.
pub(super) fn scan_csharp_regular_step(
    line: &str,
    start: usize,
    allow_interp: bool,
    out: &mut String,
) -> CSharpStringStep {
    let bytes = line.as_bytes();
    let mut pos = start;
    while pos < bytes.len() {
        let Some(rel) = memchr3(b'\\', b'"', b'{', &bytes[pos..]) else {
            out.push_str(&line[start..]);
            return CSharpStringStep::Unclosed;
        };
        let hit = pos + rel;
        match bytes[hit] {
            b'\\' => {
                if let Some(ch) = line[hit + 1..].chars().next() {
                    pos = hit + 1 + ch.len_utf8();
                } else {
                    out.push_str(&line[start..]);
                    return CSharpStringStep::Unclosed;
                }
            }
            b'"' => {
                let end = hit + 1;
                out.push_str(&line[start..end]);
                return CSharpStringStep::Closed(end);
            }
            b'{' => {
                if bytes.get(hit + 1) == Some(&b'{') {
                    pos = hit + 2;
                } else if allow_interp {
                    let next = hit + 1;
                    out.push_str(&line[start..next]);
                    return CSharpStringStep::InterpOpen(next);
                } else {
                    pos = hit + 1;
                }
            }
            _ => unreachable!(),
        }
    }
    out.push_str(&line[start..]);
    CSharpStringStep::Unclosed
}

/// Strictly O(N) scanner for C# interpolated verbatim strings (`$@"..."` / `@$"..."`),
/// honoring `""` escaped quotes, `{{` escaped braces, and pausing on `{` interpolation opens.
pub(super) fn scan_csharp_verbatim_step(
    line: &str,
    start: usize,
    allow_interp: bool,
    out: &mut String,
) -> CSharpStringStep {
    let bytes = line.as_bytes();
    let mut pos = start;
    while pos < bytes.len() {
        let Some(rel) = memchr2(b'"', b'{', &bytes[pos..]) else {
            out.push_str(&line[start..]);
            return CSharpStringStep::Unclosed;
        };
        let hit = pos + rel;
        if bytes[hit] == b'"' {
            if bytes.get(hit + 1) == Some(&b'"') {
                pos = hit + 2;
            } else {
                let end = hit + 1;
                out.push_str(&line[start..end]);
                return CSharpStringStep::Closed(end);
            }
        } else if bytes.get(hit + 1) == Some(&b'{') {
            pos = hit + 2;
        } else if allow_interp {
            let next = hit + 1;
            out.push_str(&line[start..next]);
            return CSharpStringStep::InterpOpen(next);
        } else {
            pos = hit + 1;
        }
    }
    out.push_str(&line[start..]);
    CSharpStringStep::Unclosed
}

/// Strictly O(N) scanner for C# 11 raw string literals (`"""..."""`, `""""...""""`,
/// `$"""..."""`, `$$"""..."""`), requiring `quote_count` consecutive `"` to close and
/// opening interpolation holes on runs of `>= dollar_count` `{` when `dollar_count > 0`.
pub(super) fn scan_csharp_raw_step(
    line: &str,
    start: usize,
    quote_count: usize,
    dollar_count: usize,
    allow_interp: bool,
    out: &mut String,
) -> CSharpStringStep {
    let bytes = line.as_bytes();
    let mut pos = start;
    while pos < bytes.len() {
        let rel = if dollar_count > 0 {
            memchr2(b'"', b'{', &bytes[pos..])
        } else {
            memchr(b'"', &bytes[pos..])
        };
        let Some(rel) = rel else {
            out.push_str(&line[start..]);
            return CSharpStringStep::Unclosed;
        };
        let hit = pos + rel;
        if bytes[hit] == b'"' {
            let run = bytes[hit..].iter().take_while(|&&b| b == b'"').count();
            if run >= quote_count {
                let end = hit + quote_count;
                out.push_str(&line[start..end]);
                return CSharpStringStep::Closed(end);
            }
            pos = hit + run;
        } else {
            let run = bytes[hit..].iter().take_while(|&&b| b == b'{').count();
            if allow_interp && run >= dollar_count {
                let next = hit + run;
                out.push_str(&line[start..next]);
                return CSharpStringStep::InterpOpen(next);
            }
            pos = hit + run;
        }
    }
    out.push_str(&line[start..]);
    CSharpStringStep::Unclosed
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CSharpInterpKind {
    Regular,
    Verbatim,
    Raw {
        quote_count: usize,
        dollar_count: usize,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CSharpInterpFrame {
    kind: CSharpInterpKind,
    inner_brace_depth: usize,
    paren_depth: usize,
    bracket_depth: usize,
}

impl CSharpInterpFrame {
    const fn new(kind: CSharpInterpKind) -> Self {
        Self {
            kind,
            inner_brace_depth: 0,
            paren_depth: 0,
            bracket_depth: 0,
        }
    }

    const fn at_top_level(self) -> bool {
        self.inner_brace_depth == 0 && self.paren_depth == 0 && self.bracket_depth == 0
    }

    const fn close_braces(self) -> usize {
        match self.kind {
            CSharpInterpKind::Regular | CSharpInterpKind::Verbatim => 1,
            CSharpInterpKind::Raw { dollar_count, .. } => dollar_count,
        }
    }

    const fn resume_mode(self) -> ActiveMultiline {
        match self.kind {
            CSharpInterpKind::Regular => ActiveMultiline::CSharpInterp,
            CSharpInterpKind::Verbatim => ActiveMultiline::CSharpVerbatimInterp,
            CSharpInterpKind::Raw {
                quote_count,
                dollar_count,
            } => ActiveMultiline::CSharpRaw {
                quote_count,
                dollar_count,
            },
        }
    }
}

#[derive(Debug, Default)]
pub(super) struct CSharpInterpStack {
    frames: Vec<CSharpInterpFrame>,
}

impl CSharpInterpStack {
    pub(super) const fn new() -> Self {
        Self { frames: Vec::new() }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    pub(super) fn step_regular(
        &mut self,
        line: &str,
        pos: usize,
        mode: &mut ActiveMultiline,
        code_outside: &mut String,
    ) -> Result<usize, ()> {
        let allow_interp = self.frames.len() < MAX_INTERP_DEPTH;
        match scan_csharp_regular_step(line, pos, allow_interp, code_outside) {
            CSharpStringStep::Closed(end) => {
                *mode = ActiveMultiline::None;
                Ok(end)
            }
            CSharpStringStep::InterpOpen(next) => {
                self.frames
                    .push(CSharpInterpFrame::new(CSharpInterpKind::Regular));
                *mode = ActiveMultiline::None;
                Ok(next)
            }
            CSharpStringStep::Unclosed => Err(()),
        }
    }

    pub(super) fn step_verbatim(
        &mut self,
        line: &str,
        pos: usize,
        mode: &mut ActiveMultiline,
        code_outside: &mut String,
    ) -> Result<usize, ()> {
        let allow_interp = self.frames.len() < MAX_INTERP_DEPTH;
        match scan_csharp_verbatim_step(line, pos, allow_interp, code_outside) {
            CSharpStringStep::Closed(end) => {
                *mode = ActiveMultiline::None;
                Ok(end)
            }
            CSharpStringStep::InterpOpen(next) => {
                self.frames
                    .push(CSharpInterpFrame::new(CSharpInterpKind::Verbatim));
                *mode = ActiveMultiline::None;
                Ok(next)
            }
            CSharpStringStep::Unclosed => Err(()),
        }
    }

    pub(super) fn step_raw(
        &mut self,
        line: &str,
        pos: usize,
        quote_count: usize,
        dollar_count: usize,
        mode: &mut ActiveMultiline,
        code_outside: &mut String,
    ) -> Result<usize, ()> {
        let allow_interp = dollar_count > 0 && self.frames.len() < MAX_INTERP_DEPTH;
        match scan_csharp_raw_step(
            line,
            pos,
            quote_count,
            dollar_count,
            allow_interp,
            code_outside,
        ) {
            CSharpStringStep::Closed(end) => {
                *mode = ActiveMultiline::None;
                Ok(end)
            }
            CSharpStringStep::InterpOpen(next) => {
                self.frames
                    .push(CSharpInterpFrame::new(CSharpInterpKind::Raw {
                        quote_count,
                        dollar_count,
                    }));
                *mode = ActiveMultiline::None;
                Ok(next)
            }
            CSharpStringStep::Unclosed => Err(()),
        }
    }

    /// Scans raw text inside a C# interpolation format specifier (`{expr:format}`), where
    /// `//`, `/*`, and string delimiters are literal format characters until closing `}`(s).
    pub(super) fn step_format(
        &mut self,
        line: &str,
        start: usize,
        mode: &mut ActiveMultiline,
        code_outside: &mut String,
    ) -> Result<usize, ()> {
        let Some(&top) = self.frames.last() else {
            *mode = ActiveMultiline::None;
            return Ok(start);
        };
        let step = match top.kind {
            CSharpInterpKind::Regular => scan_csharp_regular_format(line, start),
            CSharpInterpKind::Verbatim => scan_csharp_verbatim_format(line, start),
            CSharpInterpKind::Raw {
                quote_count,
                dollar_count,
            } => scan_csharp_raw_format(line, start, quote_count, dollar_count),
        };
        match step {
            CSharpFormatStep::ResumeString(end) => {
                code_outside.push_str(&line[start..end]);
                self.frames.pop();
                *mode = top.resume_mode();
                Ok(end)
            }
            CSharpFormatStep::AbortString(end) => {
                code_outside.push_str(&line[start..end]);
                self.frames.pop();
                *mode = ActiveMultiline::None;
                Ok(end)
            }
            CSharpFormatStep::Unclosed => {
                code_outside.push_str(&line[start..]);
                Err(())
            }
        }
    }

    pub(super) fn try_step_interp_token(
        &mut self,
        line: &str,
        pos: usize,
        mode: &mut ActiveMultiline,
        code_outside: &mut String,
    ) -> Option<usize> {
        let bytes = line.as_bytes();
        let b = bytes[pos];
        match b {
            b'(' => {
                if let Some(frame) = self.frames.last_mut() {
                    frame.paren_depth = frame.paren_depth.saturating_add(1);
                }
                code_outside.push('(');
                Some(pos + 1)
            }
            b')' => {
                if let Some(frame) = self.frames.last_mut() {
                    frame.paren_depth = frame.paren_depth.saturating_sub(1);
                }
                code_outside.push(')');
                Some(pos + 1)
            }
            b'[' => {
                if let Some(frame) = self.frames.last_mut() {
                    frame.bracket_depth = frame.bracket_depth.saturating_add(1);
                }
                code_outside.push('[');
                Some(pos + 1)
            }
            b']' => {
                if let Some(frame) = self.frames.last_mut() {
                    frame.bracket_depth = frame.bracket_depth.saturating_sub(1);
                }
                code_outside.push(']');
                Some(pos + 1)
            }
            b'{' => {
                if let Some(frame) = self.frames.last_mut() {
                    frame.inner_brace_depth = frame.inner_brace_depth.saturating_add(1);
                }
                code_outside.push('{');
                Some(pos + 1)
            }
            b'}' => {
                let top = *self.frames.last()?;
                if top.inner_brace_depth > 0 {
                    if let Some(frame) = self.frames.last_mut() {
                        frame.inner_brace_depth -= 1;
                    }
                    code_outside.push('}');
                    return Some(pos + 1);
                }
                let needed = top.close_braces();
                let run = bytes[pos..].iter().take_while(|&&c| c == b'}').count();
                if run >= needed {
                    let end = pos + needed;
                    code_outside.push_str(&line[pos..end]);
                    self.frames.pop();
                    *mode = top.resume_mode();
                    return Some(end);
                }
                let end = pos + run;
                code_outside.push_str(&line[pos..end]);
                Some(end)
            }
            b':' => {
                let top = *self.frames.last()?;
                if !top.at_top_level() {
                    return None;
                }
                if bytes.get(pos + 1) == Some(&b':') {
                    code_outside.push_str("::");
                    return Some(pos + 2);
                }
                code_outside.push(':');
                *mode = ActiveMultiline::CSharpInterpFormat;
                Some(pos + 1)
            }
            _ => None,
        }
    }

    pub(super) fn finish_eol(&mut self, mode: &mut ActiveMultiline) {
        if *mode == ActiveMultiline::CSharpInterp {
            *mode = ActiveMultiline::None;
        } else if *mode == ActiveMultiline::CSharpInterpFormat
            && self
                .frames
                .last()
                .is_some_and(|f| f.kind == CSharpInterpKind::Regular)
        {
            self.frames.pop();
            *mode = ActiveMultiline::None;
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CSharpFormatStep {
    ResumeString(usize),
    AbortString(usize),
    Unclosed,
}

fn scan_csharp_regular_format(line: &str, start: usize) -> CSharpFormatStep {
    let bytes = line.as_bytes();
    let mut pos = start;
    while pos < bytes.len() {
        let Some(rel) = memchr3(b'\\', b'}', b'"', &bytes[pos..]) else {
            return CSharpFormatStep::Unclosed;
        };
        let hit = pos + rel;
        match bytes[hit] {
            b'\\' => {
                if let Some(ch) = line[hit + 1..].chars().next() {
                    pos = hit + 1 + ch.len_utf8();
                } else {
                    return CSharpFormatStep::Unclosed;
                }
            }
            b'}' => return CSharpFormatStep::ResumeString(hit + 1),
            b'"' => return CSharpFormatStep::AbortString(hit + 1),
            _ => unreachable!(),
        }
    }
    CSharpFormatStep::Unclosed
}

fn scan_csharp_verbatim_format(line: &str, start: usize) -> CSharpFormatStep {
    let bytes = line.as_bytes();
    let mut pos = start;
    while pos < bytes.len() {
        let Some(rel) = memchr2(b'"', b'}', &bytes[pos..]) else {
            return CSharpFormatStep::Unclosed;
        };
        let hit = pos + rel;
        if bytes[hit] == b'"' {
            if bytes.get(hit + 1) == Some(&b'"') {
                pos = hit + 2;
            } else {
                return CSharpFormatStep::AbortString(hit + 1);
            }
        } else {
            return CSharpFormatStep::ResumeString(hit + 1);
        }
    }
    CSharpFormatStep::Unclosed
}

fn scan_csharp_raw_format(
    line: &str,
    start: usize,
    quote_count: usize,
    dollar_count: usize,
) -> CSharpFormatStep {
    let bytes = line.as_bytes();
    let mut pos = start;
    while pos < bytes.len() {
        let Some(rel) = memchr2(b'"', b'}', &bytes[pos..]) else {
            return CSharpFormatStep::Unclosed;
        };
        let hit = pos + rel;
        if bytes[hit] == b'"' {
            let run = bytes[hit..].iter().take_while(|&&c| c == b'"').count();
            if run >= quote_count {
                return CSharpFormatStep::AbortString(hit + quote_count);
            }
            pos = hit + run;
        } else {
            let run = bytes[hit..].iter().take_while(|&&c| c == b'}').count();
            if run >= dollar_count {
                return CSharpFormatStep::ResumeString(hit + dollar_count);
            }
            pos = hit + run;
        }
    }
    CSharpFormatStep::Unclosed
}

#[cfg(test)]
#[path = "../../tests/unit/scanner/csharp_strings.rs"]
mod tests;
