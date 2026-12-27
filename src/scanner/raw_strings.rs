use memchr::{memchr2, memmem};

use super::multiline_scan::ActiveMultiline;

const MAX_INTERP_DEPTH: usize = 64;

/// Strictly O(1)-per-byte forward state machine for C/C++ numeric literals so `'` digit
/// separators are classified in O(N) total time without backward re-scanning.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum CppNumState {
    #[default]
    Ready,
    Ident,
    LeadingZero,
    HexPrefix,
    HexInt,
    HexDot {
        has_digits: bool,
    },
    HexFrac,
    BinPrefix,
    BinInt,
    DecInt,
    DecDot {
        has_digits: bool,
    },
    DecFrac,
    ExpStart,
    ExpSign,
    ExpDigits,
}

impl CppNumState {
    pub(super) fn try_step_digit_sep(
        &mut self,
        bytes: &[u8],
        pos: usize,
        has_c_splice: bool,
        is_c_splice_tail: bool,
    ) -> bool {
        if let Some(next_state) = self.accepts_digit_sep(bytes.get(pos + 1).copied()) {
            *self = next_state;
            return true;
        }
        if has_c_splice && self.can_precede_digit_sep() && is_c_splice_tail {
            return true;
        }
        *self = Self::Ready;
        false
    }

    pub(super) const fn can_precede_digit_sep(self) -> bool {
        matches!(
            self,
            Self::LeadingZero
                | Self::DecInt
                | Self::DecFrac
                | Self::ExpDigits
                | Self::HexInt
                | Self::HexFrac
                | Self::BinInt
        )
    }

    pub(super) const fn accepts_digit_sep(self, next: Option<u8>) -> Option<Self> {
        let Some(b) = next else {
            return None;
        };
        match self {
            Self::LeadingZero | Self::DecInt if b.is_ascii_digit() => Some(Self::DecInt),
            Self::DecFrac if b.is_ascii_digit() => Some(Self::DecFrac),
            Self::ExpDigits if b.is_ascii_digit() => Some(Self::ExpDigits),
            Self::HexInt if b.is_ascii_hexdigit() => Some(Self::HexInt),
            Self::HexFrac if b.is_ascii_hexdigit() => Some(Self::HexFrac),
            Self::BinInt if matches!(b, b'0' | b'1') => Some(Self::BinInt),
            _ => None,
        }
    }

    pub(super) const fn advance(self, b: u8) -> Self {
        match self {
            Self::Ready => match b {
                b'0' => Self::LeadingZero,
                b'1'..=b'9' => Self::DecInt,
                b'.' => Self::DecDot { has_digits: false },
                _ => Self::ident_or_ready(b),
            },
            Self::Ident => Self::ident_or_ready(b),
            Self::LeadingZero => match b {
                b'x' | b'X' => Self::HexPrefix,
                b'b' | b'B' => Self::BinPrefix,
                _ => self.advance_dec(b),
            },
            Self::HexPrefix | Self::HexInt | Self::HexDot { .. } | Self::HexFrac => {
                self.advance_hex(b)
            }
            Self::BinPrefix | Self::BinInt => match b {
                b'0' | b'1' => Self::BinInt,
                _ => Self::ident_or_ready(b),
            },
            Self::DecInt | Self::DecDot { .. } | Self::DecFrac => self.advance_dec(b),
            Self::ExpStart => match b {
                b'+' | b'-' => Self::ExpSign,
                b'0'..=b'9' => Self::ExpDigits,
                _ => Self::ident_or_ready(b),
            },
            Self::ExpSign | Self::ExpDigits => match b {
                b'0'..=b'9' => Self::ExpDigits,
                _ => Self::ident_or_ready(b),
            },
        }
    }

    const fn advance_hex(self, b: u8) -> Self {
        match (self, b) {
            (Self::HexPrefix | Self::HexInt, _) if b.is_ascii_hexdigit() => Self::HexInt,
            (Self::HexDot { .. } | Self::HexFrac, _) if b.is_ascii_hexdigit() => Self::HexFrac,
            (Self::HexPrefix, b'.') => Self::HexDot { has_digits: false },
            (Self::HexInt, b'.') => Self::HexDot { has_digits: true },
            (Self::HexInt | Self::HexFrac | Self::HexDot { has_digits: true }, b'p' | b'P') => {
                Self::ExpStart
            }
            _ => Self::ident_or_ready(b),
        }
    }

    const fn advance_dec(self, b: u8) -> Self {
        match (self, b) {
            (Self::LeadingZero | Self::DecInt, b'0'..=b'9') => Self::DecInt,
            (Self::DecDot { .. } | Self::DecFrac, b'0'..=b'9') => Self::DecFrac,
            (Self::LeadingZero | Self::DecInt, b'.') => Self::DecDot { has_digits: true },
            (
                Self::LeadingZero
                | Self::DecInt
                | Self::DecFrac
                | Self::DecDot { has_digits: true },
                b'e' | b'E',
            ) => Self::ExpStart,
            _ => Self::ident_or_ready(b),
        }
    }

    const fn ident_or_ready(b: u8) -> Self {
        if is_ident_start_or_cont(b) {
            Self::Ident
        } else {
            Self::Ready
        }
    }
}

const fn is_ident_start_or_cont(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b >= 0x80
}

pub(super) fn is_raw_r_prefix(bytes: &[u8], pos: usize) -> bool {
    pos > 0
        && bytes[pos - 1] == b'r'
        && (pos == 1 || !(bytes[pos - 2].is_ascii_alphanumeric() || bytes[pos - 2] == b'_'))
}

const MAX_SQL_DOLLAR_TAG_BYTES: usize = 256;

const fn is_sql_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_' || b >= 0x80
}

const fn is_sql_ident_cont(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b >= 0x80
}

/// Matches PostgreSQL dollar-quoted string openers (`$$` and `$tag$`) at `bytes[pos] == b'$'`,
/// capping tag length at 256 bytes so unclosed tags stay strictly O(1) bounded.
pub(super) fn try_open_sql_dollar_quote(
    line: &str,
    pos: usize,
    out: &mut String,
) -> Option<(String, usize)> {
    let bytes = line.as_bytes();
    if bytes.get(pos) != Some(&b'$') || (pos > 0 && is_sql_ident_cont(bytes[pos - 1])) {
        return None;
    }
    if bytes.get(pos + 1) == Some(&b'$') {
        out.push_str("$$");
        return Some(("$$".to_owned(), pos + 2));
    }
    let tag_start = pos + 1;
    if !bytes
        .get(tag_start)
        .copied()
        .is_some_and(is_sql_ident_start)
    {
        return None;
    }
    let limit = (tag_start + MAX_SQL_DOLLAR_TAG_BYTES).min(bytes.len());
    let mut scan = tag_start + 1;
    while scan < bytes.len() && scan <= limit {
        let b = bytes[scan];
        if b == b'$' {
            let next_pos = scan + 1;
            let close_seq = line[pos..next_pos].to_owned();
            out.push_str(&close_seq);
            return Some((close_seq, next_pos));
        }
        if scan == limit || !is_sql_ident_cont(b) {
            return None;
        }
        scan += 1;
    }
    None
}

/// Returns `true` when `bytes[pos] == b'\''` is preceded by a standalone PostgreSQL `E`/`e`
/// escape-string prefix rather than an identifier ending in `E`/`e` (e.g. `TABLE'x'`).
pub(super) fn is_sql_escape_string_prefix(bytes: &[u8], pos: usize) -> bool {
    pos > 0
        && matches!(bytes[pos - 1], b'E' | b'e')
        && (pos == 1 || !is_sql_ident_cont(bytes[pos - 2]))
}

#[derive(Debug, Default)]
pub(super) struct SwiftInterpStack {
    frames: Vec<SwiftStringFrame>,
}

impl SwiftInterpStack {
    pub(super) const fn new() -> Self {
        Self { frames: Vec::new() }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    pub(super) fn open_hash(
        line: &str,
        pos: usize,
        mode: &mut ActiveMultiline,
        code_outside: &mut String,
    ) -> usize {
        match try_open_swift_raw_string(line, pos, code_outside) {
            SwiftHashStep::Opened {
                hashes,
                triple,
                next_pos,
            } => {
                *mode = ActiveMultiline::SwiftRaw { hashes, triple };
                next_pos
            }
            SwiftHashStep::PlainHashes(next_pos) => next_pos,
        }
    }

    pub(super) fn step_raw(
        &mut self,
        line: &str,
        pos: usize,
        hashes: usize,
        triple: bool,
        mode: &mut ActiveMultiline,
        code_outside: &mut String,
    ) -> Result<usize, ()> {
        let allow_interp = self.frames.len() < MAX_INTERP_DEPTH;
        match scan_swift_raw_step(line, pos, hashes, triple, allow_interp, code_outside) {
            SwiftRawStep::Closed(end) => {
                *mode = ActiveMultiline::None;
                Ok(end)
            }
            SwiftRawStep::InterpOpen(next) => {
                self.frames.push(SwiftStringFrame {
                    hashes,
                    triple,
                    paren_depth: 1,
                });
                *mode = ActiveMultiline::None;
                Ok(next)
            }
            SwiftRawStep::Unclosed => Err(()),
        }
    }

    pub(super) fn try_step_paren(
        &mut self,
        b: u8,
        pos: usize,
        mode: &mut ActiveMultiline,
        code_outside: &mut String,
    ) -> Option<usize> {
        if b == b'(' {
            if let Some(frame) = self.frames.last_mut() {
                frame.paren_depth = frame.paren_depth.saturating_add(1);
            }
            code_outside.push('(');
            return Some(pos + 1);
        }
        if b == b')' {
            code_outside.push(')');
            let resume = match self.frames.last_mut() {
                Some(frame) if frame.paren_depth > 1 => {
                    frame.paren_depth -= 1;
                    None
                }
                Some(_) => self.frames.pop(),
                None => None,
            };
            if let Some(frame) = resume {
                *mode = ActiveMultiline::SwiftRaw {
                    hashes: frame.hashes,
                    triple: frame.triple,
                };
            }
            return Some(pos + 1);
        }
        None
    }

    pub(super) fn finish_eol(&mut self, mode: &mut ActiveMultiline) {
        if matches!(*mode, ActiveMultiline::SwiftRaw { triple: false, .. }) {
            *mode = ActiveMultiline::None;
        }
        if *mode == ActiveMultiline::None {
            while self.frames.last().is_some_and(|f| !f.triple) {
                self.frames.pop();
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum CppRawPrefixState {
    #[default]
    None,
    U,
    U8,
    Wide,
    Ready,
    Blocked,
}

impl CppRawPrefixState {
    const fn as_bytes(self) -> &'static [u8] {
        match self {
            Self::None | Self::Blocked => b"",
            Self::U => b"u",
            Self::U8 => b"u8",
            Self::Wide => b"U",
            Self::Ready => b"R",
        }
    }
}

fn classify_cpp_raw_prefix_slice(prefix: &[u8]) -> CppRawPrefixState {
    match prefix {
        b"u" => CppRawPrefixState::U,
        b"u8" => CppRawPrefixState::U8,
        b"U" | b"L" => CppRawPrefixState::Wide,
        b"R" | b"uR" | b"UR" | b"LR" | b"u8R" => CppRawPrefixState::Ready,
        _ => CppRawPrefixState::Blocked,
    }
}

/// Computes the pending C++ raw-string prefix state immediately before a single-`\` EOL splice.
pub(super) fn cpp_raw_prefix_before_splice(
    carried: CppRawPrefixState,
    bytes: &[u8],
    splice_pos: usize,
) -> CppRawPrefixState {
    if carried != CppRawPrefixState::None
        && bytes[..splice_pos].iter().all(u8::is_ascii_alphanumeric)
    {
        if carried == CppRawPrefixState::Blocked {
            return CppRawPrefixState::Blocked;
        }
        let prev = carried.as_bytes();
        let total = prev.len() + splice_pos;
        if total > 3 {
            return CppRawPrefixState::Blocked;
        }
        let mut buf = [0u8; 3];
        buf[..prev.len()].copy_from_slice(prev);
        buf[prev.len()..total].copy_from_slice(&bytes[..splice_pos]);
        return classify_cpp_raw_prefix_slice(&buf[..total]);
    }
    if splice_pos == 0 || !is_ident_start_or_cont(bytes[splice_pos - 1]) {
        return CppRawPrefixState::None;
    }
    let mut start = splice_pos;
    while start > 0 && is_ident_start_or_cont(bytes[start - 1]) {
        start -= 1;
    }
    classify_cpp_raw_prefix_slice(&bytes[start..splice_pos])
}

/// Matches ISO C++ `[lex.string]` raw string opener `(u8|u|U|L)?R"delim(` at `bytes[pos] == b'"'`,
/// including prefixes spliced across preceding lines via single-`\` line continuations,
/// where `delim` is `0..=16` non-whitespace/non-control bytes excluding `(`, `)`, `\`.
/// Returns `(close_sequence, next_pos_after_open_paren)` on match.
pub(super) fn try_open_cpp_raw_string_with_carried(
    line: &str,
    pos: usize,
    carried: CppRawPrefixState,
    out: &mut String,
) -> Option<(String, usize)> {
    let bytes = line.as_bytes();
    if bytes.get(pos) != Some(&b'"') || !has_cpp_raw_prefix_with_carried(bytes, pos, carried) {
        return None;
    }
    let delim_start = pos + 1;
    let limit = (delim_start + 16).min(bytes.len());
    let mut scan = delim_start;
    while scan <= limit && scan < bytes.len() {
        let b = bytes[scan];
        if b == b'(' {
            let delim = &line[delim_start..scan];
            let mut close_seq = String::with_capacity(delim.len() + 2);
            close_seq.push(')');
            close_seq.push_str(delim);
            close_seq.push('"');
            let next_pos = scan + 1;
            out.push_str(&line[pos..next_pos]);
            return Some((close_seq, next_pos));
        }
        if scan == limit
            || b.is_ascii_whitespace()
            || b.is_ascii_control()
            || matches!(b, b')' | b'\\')
        {
            return None;
        }
        scan += 1;
    }
    None
}

#[cfg(test)]
pub(super) fn try_open_cpp_raw_string(
    line: &str,
    pos: usize,
    out: &mut String,
) -> Option<(String, usize)> {
    try_open_cpp_raw_string_with_carried(line, pos, CppRawPrefixState::None, out)
}

fn has_cpp_raw_prefix_with_carried(
    bytes: &[u8],
    quote_pos: usize,
    carried: CppRawPrefixState,
) -> bool {
    if carried != CppRawPrefixState::None
        && bytes[..quote_pos].iter().all(u8::is_ascii_alphanumeric)
    {
        if carried == CppRawPrefixState::Blocked {
            return false;
        }
        let prev = carried.as_bytes();
        let total = prev.len() + quote_pos;
        if total > 3 {
            return false;
        }
        let mut buf = [0u8; 3];
        buf[..prev.len()].copy_from_slice(prev);
        buf[prev.len()..total].copy_from_slice(&bytes[..quote_pos]);
        return classify_cpp_raw_prefix_slice(&buf[..total]) == CppRawPrefixState::Ready;
    }
    has_cpp_raw_prefix(bytes, quote_pos)
}

fn has_cpp_raw_prefix(bytes: &[u8], quote_pos: usize) -> bool {
    if quote_pos == 0 || bytes[quote_pos - 1] != b'R' {
        return false;
    }
    let prefix_start = if quote_pos >= 3 && &bytes[quote_pos - 3..quote_pos] == b"u8R" {
        quote_pos - 3
    } else if quote_pos >= 2 && matches!(bytes[quote_pos - 2], b'u' | b'U' | b'L') {
        quote_pos - 2
    } else {
        quote_pos - 1
    };
    prefix_start == 0
        || !(bytes[prefix_start - 1].is_ascii_alphanumeric() || bytes[prefix_start - 1] == b'_')
}

pub(super) fn scan_delimited_raw_close(
    line: &str,
    pos: usize,
    close_seq: &str,
    out: &mut String,
) -> Option<usize> {
    let bytes = line.as_bytes();
    let Some(rel) = memmem::find(&bytes[pos..], close_seq.as_bytes()) else {
        out.push_str(&line[pos..]);
        return None;
    };
    let end = pos + rel + close_seq.len();
    out.push_str(&line[pos..end]);
    Some(end)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SwiftHashStep {
    /// Opened `#+"..."#+` or `#+"\"\"...\"\"\"#+`; caller enters `ActiveMultiline::SwiftRaw`.
    Opened {
        hashes: usize,
        triple: bool,
        next_pos: usize,
    },
    /// Run of `#` not followed by `"`; caller advances past the whole run in O(1) amortized time.
    PlainHashes(usize),
}

/// Per Swift grammar, a multiline string opener (`"""` or `#"""`) must be followed solely by
/// optional horizontal whitespace until EOL; otherwise `#"""#` / `#"""hello""#` is single-line.
pub(super) fn is_swift_multiline_open(bytes: &[u8], quote_pos: usize) -> bool {
    bytes[quote_pos..].starts_with(b"\"\"\"")
        && bytes[quote_pos + 3..]
            .iter()
            .all(|&b| matches!(b, b' ' | b'\t' | b'\r'))
}

pub(super) fn try_open_swift_raw_string(line: &str, pos: usize, out: &mut String) -> SwiftHashStep {
    let bytes = line.as_bytes();
    let hashes = bytes[pos..].iter().take_while(|&&b| b == b'#').count();
    let after_hashes = pos + hashes;
    if bytes.get(after_hashes) != Some(&b'"') {
        out.push_str(&line[pos..after_hashes]);
        return SwiftHashStep::PlainHashes(after_hashes);
    }
    let triple = is_swift_multiline_open(bytes, after_hashes);
    let next_pos = after_hashes + if triple { 3 } else { 1 };
    out.push_str(&line[pos..next_pos]);
    SwiftHashStep::Opened {
        hashes,
        triple,
        next_pos,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct SwiftStringFrame {
    pub(super) hashes: usize,
    pub(super) triple: bool,
    pub(super) paren_depth: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SwiftRawStep {
    Closed(usize),
    InterpOpen(usize),
    Unclosed,
}

/// Strictly O(N) scanner for a Swift regular (`hashes == 0`) or extended-delimiter
/// (`hashes > 0`, `#"..."#` / `#"""..."""#`) string literal, pausing at `\#*(` interpolations.
pub(super) fn scan_swift_raw_step(
    line: &str,
    start: usize,
    hashes: usize,
    triple: bool,
    allow_interp: bool,
    out: &mut String,
) -> SwiftRawStep {
    let bytes = line.as_bytes();
    let mut pos = start;
    let q_len = if triple { 3 } else { 1 };
    while pos < bytes.len() {
        let Some(rel) = memchr2(b'\\', b'"', &bytes[pos..]) else {
            out.push_str(&line[start..]);
            return SwiftRawStep::Unclosed;
        };
        let hit = pos + rel;
        if bytes[hit] == b'\\' {
            let run = bytes[hit + 1..]
                .iter()
                .take(hashes)
                .take_while(|&&b| b == b'#')
                .count();
            if run == hashes {
                let esc_pos = hit + 1 + hashes;
                if allow_interp && bytes.get(esc_pos) == Some(&b'(') {
                    let next = esc_pos + 1;
                    out.push_str(&line[start..next]);
                    return SwiftRawStep::InterpOpen(next);
                }
                if let Some(ch) = line[esc_pos..].chars().next() {
                    pos = esc_pos + ch.len_utf8();
                } else {
                    out.push_str(&line[start..]);
                    return SwiftRawStep::Unclosed;
                }
            } else {
                pos = hit + 1 + run;
            }
        } else if !triple || bytes[hit..].starts_with(b"\"\"\"") {
            let run = bytes[hit + q_len..]
                .iter()
                .take(hashes)
                .take_while(|&&b| b == b'#')
                .count();
            if run == hashes {
                let end = hit + q_len + hashes;
                out.push_str(&line[start..end]);
                return SwiftRawStep::Closed(end);
            }
            pos = if run > 0 { hit + q_len + run } else { hit + 1 };
        } else {
            pos = hit + 1;
        }
    }
    out.push_str(&line[start..]);
    SwiftRawStep::Unclosed
}

#[cfg(test)]
pub(super) fn scan_swift_raw_close(
    line: &str,
    start: usize,
    hashes: usize,
    triple: bool,
    out: &mut String,
) -> Option<usize> {
    match scan_swift_raw_step(line, start, hashes, triple, false, out) {
        SwiftRawStep::Closed(end) => Some(end),
        SwiftRawStep::InterpOpen(_) | SwiftRawStep::Unclosed => None,
    }
}

/// Precomputes the unique byte offset where a `.env` value begins (`KEY="..."` or
/// `export KEY = '...'`), matching `src/extractors/structured/dotenv.rs`, in O(N) once per line
/// so quote checks stay strictly O(1) per quote.
pub(super) fn dotenv_value_start_pos(bytes: &[u8]) -> Option<usize> {
    let eq_idx = memchr::memchr(b'=', bytes)?;
    if !bytes[..eq_idx].iter().any(|&b| !matches!(b, b' ' | b'\t')) {
        return None;
    }
    let ws = bytes[eq_idx + 1..]
        .iter()
        .take_while(|&&b| matches!(b, b' ' | b'\t'))
        .count();
    Some(eq_idx + 1 + ws)
}

#[cfg(test)]
pub(super) fn is_dotenv_value_start(bytes: &[u8], pos: usize) -> bool {
    dotenv_value_start_pos(bytes) == Some(pos)
}

#[cfg(test)]
#[path = "../../tests/unit/scanner/raw_strings.rs"]
mod tests;
