use memchr::{memchr, memchr2};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct HeredocSpec {
    pub(super) delimiter: Vec<u8>,
    pub(super) strip_tabs: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HeredocDelimQuote {
    None,
    Single,
    Double,
    AnsiC,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PartialHeredoc {
    delimiter: Vec<u8>,
    strip_tabs: bool,
    stop_on_backtick: bool,
    had_quotes: bool,
    quote: HeredocDelimQuote,
}

impl PartialHeredoc {
    fn saw_delim_bytes(&self) -> bool {
        self.had_quotes || !self.delimiter.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum HeredocParseStep {
    Complete(HeredocSpec, usize),
    Continued(PartialHeredoc),
    NotHeredoc,
}

pub(super) const fn is_shell_comment_boundary(b: u8) -> bool {
    b.is_ascii_whitespace() || matches!(b, b';' | b')' | b'&' | b'|' | b'(')
}

pub(super) const fn is_shell_word_boundary(b: u8) -> bool {
    b.is_ascii_whitespace() || matches!(b, b';' | b'&' | b'|' | b'(' | b')' | b'<' | b'>')
}

pub(super) fn push_escaped_char(line: &str, backslash_pos: usize, out: &mut String) -> usize {
    out.push('\\');
    if let Some(escaped) = line[backslash_pos + 1..].chars().next() {
        out.push(escaped);
        backslash_pos + 1 + escaped.len_utf8()
    } else {
        backslash_pos + 1
    }
}

pub(super) fn push_utf8_char(line: &str, pos: usize, out: &mut String) -> usize {
    let ch = line[pos..].chars().next().unwrap_or(' ');
    out.push(ch);
    pos + ch.len_utf8()
}

pub(super) fn start_shell_heredoc_operator(
    line: &str,
    start: usize,
    stop_on_backtick: bool,
) -> HeredocParseStep {
    let bytes = line.as_bytes();
    let mut pos = start + 2;
    let strip_tabs = bytes.get(pos) == Some(&b'-');
    if strip_tabs {
        pos += 1;
    }
    let partial = PartialHeredoc {
        delimiter: Vec::new(),
        strip_tabs,
        stop_on_backtick,
        had_quotes: false,
        quote: HeredocDelimQuote::None,
    };
    step_shell_heredoc_delim(line, pos, partial)
}

pub(super) fn continue_shell_heredoc_operator(
    line: &str,
    partial: PartialHeredoc,
) -> HeredocParseStep {
    step_shell_heredoc_delim(line, 0, partial)
}

fn step_shell_heredoc_delim(
    line: &str,
    mut pos: usize,
    mut state: PartialHeredoc,
) -> HeredocParseStep {
    let bytes = line.as_bytes();
    if state.quote == HeredocDelimQuote::None && !state.saw_delim_bytes() {
        while bytes.get(pos).is_some_and(|&b| b == b' ' || b == b'\t') {
            pos += 1;
        }
    }

    while pos < bytes.len() {
        match state.quote {
            HeredocDelimQuote::Single => {
                if let Some(next) = read_single_quoted_delim(line, pos, &mut state.delimiter) {
                    state.quote = HeredocDelimQuote::None;
                    pos = next;
                } else {
                    state.delimiter.push(b'\n');
                    return HeredocParseStep::Continued(state);
                }
            }
            HeredocDelimQuote::Double => {
                match read_double_quoted_delim(line, pos, &mut state.delimiter) {
                    DelimQuoteStep::Closed(next) => {
                        state.quote = HeredocDelimQuote::None;
                        pos = next;
                    }
                    DelimQuoteStep::LineContinued => return HeredocParseStep::Continued(state),
                    DelimQuoteStep::Unclosed => {
                        state.delimiter.push(b'\n');
                        return HeredocParseStep::Continued(state);
                    }
                }
            }
            HeredocDelimQuote::AnsiC => {
                if let Some(next) = read_ansi_c_quoted_delim(line, pos, &mut state.delimiter) {
                    state.quote = HeredocDelimQuote::None;
                    pos = next;
                } else {
                    state.delimiter.push(b'\n');
                    return HeredocParseStep::Continued(state);
                }
            }
            HeredocDelimQuote::None => match step_unquoted_delim_byte(line, pos, &mut state) {
                UnquotedDelimStep::Advance(next) => pos = next,
                UnquotedDelimStep::LineContinued => return HeredocParseStep::Continued(state),
                UnquotedDelimStep::Stop => break,
            },
        }
    }

    if !state.had_quotes && state.delimiter.is_empty() {
        return HeredocParseStep::NotHeredoc;
    }
    HeredocParseStep::Complete(
        HeredocSpec {
            delimiter: state.delimiter,
            strip_tabs: state.strip_tabs,
        },
        pos,
    )
}

enum UnquotedDelimStep {
    Advance(usize),
    LineContinued,
    Stop,
}

fn step_unquoted_delim_byte(
    line: &str,
    pos: usize,
    state: &mut PartialHeredoc,
) -> UnquotedDelimStep {
    let bytes = line.as_bytes();
    let b = bytes[pos];
    if b.is_ascii_whitespace()
        || matches!(b, b';' | b'&' | b'|' | b'>' | b'<' | b'(' | b')')
        || (b == b'`' && state.stop_on_backtick)
        || (b == b'#' && !state.saw_delim_bytes())
    {
        return UnquotedDelimStep::Stop;
    }
    match b {
        b'$' if bytes.get(pos + 1) == Some(&b'\'') => {
            state.had_quotes = true;
            state.quote = HeredocDelimQuote::AnsiC;
            UnquotedDelimStep::Advance(pos + 2)
        }
        b'$' if bytes.get(pos + 1) == Some(&b'"') => {
            state.had_quotes = true;
            state.quote = HeredocDelimQuote::Double;
            UnquotedDelimStep::Advance(pos + 2)
        }
        b'\'' => {
            state.had_quotes = true;
            state.quote = HeredocDelimQuote::Single;
            UnquotedDelimStep::Advance(pos + 1)
        }
        b'"' => {
            state.had_quotes = true;
            state.quote = HeredocDelimQuote::Double;
            UnquotedDelimStep::Advance(pos + 1)
        }
        b'\\' => {
            if pos + 1 == bytes.len() {
                return UnquotedDelimStep::LineContinued;
            }
            let ch = line[pos + 1..].chars().next().unwrap_or(' ');
            let next = pos + 1 + ch.len_utf8();
            state.delimiter.extend_from_slice(&bytes[pos + 1..next]);
            UnquotedDelimStep::Advance(next)
        }
        _ => {
            let ch = line[pos..].chars().next().unwrap_or(' ');
            let next = pos + ch.len_utf8();
            state.delimiter.extend_from_slice(&bytes[pos..next]);
            UnquotedDelimStep::Advance(next)
        }
    }
}

#[cfg(test)]
pub(super) fn parse_shell_heredoc_operator(
    line: &str,
    start: usize,
) -> Option<(HeredocSpec, usize)> {
    match start_shell_heredoc_operator(line, start, false) {
        HeredocParseStep::Complete(spec, end) => Some((spec, end)),
        HeredocParseStep::Continued(_) | HeredocParseStep::NotHeredoc => None,
    }
}

enum DelimQuoteStep {
    Closed(usize),
    LineContinued,
    Unclosed,
}

fn read_ansi_c_quoted_delim(line: &str, mut pos: usize, delimiter: &mut Vec<u8>) -> Option<usize> {
    let bytes = line.as_bytes();
    while pos < bytes.len() {
        if bytes[pos] == b'\\' && pos + 1 < bytes.len() {
            pos = decode_ansi_c_escape(line, pos, delimiter);
        } else if bytes[pos] == b'\'' {
            return Some(pos + 1);
        } else {
            let ch = line[pos..].chars().next().unwrap_or(' ');
            let next = pos + ch.len_utf8();
            delimiter.extend_from_slice(&bytes[pos..next]);
            pos = next;
        }
    }
    None
}

fn decode_ansi_c_escape(line: &str, pos: usize, delimiter: &mut Vec<u8>) -> usize {
    let bytes = line.as_bytes();
    match bytes[pos + 1] {
        b'n' => delimiter.push(b'\n'),
        b'r' => delimiter.push(b'\r'),
        b't' => delimiter.push(b'\t'),
        b'a' => delimiter.push(0x07),
        b'b' => delimiter.push(0x08),
        b'e' | b'E' => delimiter.push(0x1b),
        b'f' => delimiter.push(0x0c),
        b'v' => delimiter.push(0x0b),
        b @ (b'\'' | b'"' | b'\\' | b'?') => delimiter.push(b),
        b'x' => return decode_ansi_c_hex_byte(bytes, pos, delimiter),
        b'u' => return decode_ansi_c_unicode(bytes, pos, 4, delimiter),
        b'U' => return decode_ansi_c_unicode(bytes, pos, 8, delimiter),
        b'c' => return decode_ansi_c_ctrl(line, pos, delimiter),
        b'0'..=b'7' => return decode_ansi_c_octal(bytes, pos, delimiter),
        _ => {
            let ch = line[pos + 1..].chars().next().unwrap_or(' ');
            let next = pos + 1 + ch.len_utf8();
            delimiter.push(b'\\');
            delimiter.extend_from_slice(&bytes[pos + 1..next]);
            return next;
        }
    }
    pos + 2
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn decode_ansi_c_hex_byte(bytes: &[u8], pos: usize, delimiter: &mut Vec<u8>) -> usize {
    let mut val = 0u8;
    let mut digits = 0usize;
    while digits < 2 {
        let Some(&b) = bytes.get(pos + 2 + digits) else {
            break;
        };
        let Some(d) = hex_nibble(b) else {
            break;
        };
        val = (val << 4) | d;
        digits += 1;
    }
    if digits == 0 {
        delimiter.extend_from_slice(b"\\x");
        return pos + 2;
    }
    delimiter.push(val);
    pos + 2 + digits
}

fn decode_ansi_c_octal(bytes: &[u8], pos: usize, delimiter: &mut Vec<u8>) -> usize {
    let mut val = 0u8;
    let mut digits = 0usize;
    while digits < 3 {
        let Some(&b) = bytes.get(pos + 1 + digits) else {
            break;
        };
        if !matches!(b, b'0'..=b'7') {
            break;
        }
        val = val.wrapping_shl(3) | (b - b'0');
        digits += 1;
    }
    delimiter.push(val);
    pos + 1 + digits
}

fn decode_ansi_c_ctrl(line: &str, pos: usize, delimiter: &mut Vec<u8>) -> usize {
    let bytes = line.as_bytes();
    if pos + 2 >= bytes.len() {
        delimiter.extend_from_slice(b"\\c");
        return pos + 2;
    }
    if bytes[pos + 2] == b'\\' && bytes.get(pos + 3) == Some(&b'\\') {
        delimiter.push(b'\\' & 0x1f);
        return pos + 4;
    }
    let ch = line[pos + 2..].chars().next().unwrap_or(' ');
    delimiter.push(bytes[pos + 2] & 0x1f);
    pos + 2 + ch.len_utf8()
}

fn decode_ansi_c_unicode(
    bytes: &[u8],
    pos: usize,
    max_digits: usize,
    delimiter: &mut Vec<u8>,
) -> usize {
    let mut val = 0u32;
    let mut digits = 0usize;
    while digits < max_digits {
        let Some(&b) = bytes.get(pos + 2 + digits) else {
            break;
        };
        let Some(d) = hex_nibble(b) else {
            break;
        };
        val = (val << 4) | u32::from(d);
        digits += 1;
    }
    let end = pos + 2 + digits;
    if digits == 0 {
        delimiter.extend_from_slice(&bytes[pos..pos + 2]);
        return pos + 2;
    }
    if let Some(ch) = char::from_u32(val) {
        let mut buf = [0u8; 4];
        delimiter.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
    } else {
        delimiter.extend_from_slice(&bytes[pos..end]);
    }
    end
}

fn read_single_quoted_delim(line: &str, start: usize, delimiter: &mut Vec<u8>) -> Option<usize> {
    let bytes = line.as_bytes();
    if let Some(rel) = memchr(b'\'', &bytes[start..]) {
        delimiter.extend_from_slice(&bytes[start..start + rel]);
        Some(start + rel + 1)
    } else {
        delimiter.extend_from_slice(&bytes[start..]);
        None
    }
}

fn read_double_quoted_delim(line: &str, mut pos: usize, delimiter: &mut Vec<u8>) -> DelimQuoteStep {
    let bytes = line.as_bytes();
    while pos < bytes.len() {
        if bytes[pos] == b'\\' {
            if pos + 1 == bytes.len() {
                return DelimQuoteStep::LineContinued;
            }
            let ch = line[pos + 1..].chars().next().unwrap_or(' ');
            let next = pos + 1 + ch.len_utf8();
            if matches!(ch, '$' | '`' | '"' | '\\') {
                delimiter.extend_from_slice(&bytes[pos + 1..next]);
            } else if ch != '\n' {
                delimiter.push(b'\\');
                delimiter.extend_from_slice(&bytes[pos + 1..next]);
            }
            pos = next;
        } else if bytes[pos] == b'"' {
            return DelimQuoteStep::Closed(pos + 1);
        } else {
            let ch = line[pos..].chars().next().unwrap_or(' ');
            let next = pos + ch.len_utf8();
            delimiter.extend_from_slice(&bytes[pos..next]);
            pos = next;
        }
    }
    DelimQuoteStep::Unclosed
}

pub(super) fn is_shell_standalone_arith_open(bytes: &[u8], pos: usize) -> bool {
    const KEYWORDS: &[&[u8]] = &[
        b"for", b"if", b"elif", b"while", b"until", b"then", b"do", b"else",
    ];
    if pos == 0 {
        return true;
    }
    let prev = bytes[pos - 1];
    if prev.is_ascii_whitespace() || matches!(prev, b';' | b'|' | b'&' | b'{' | b'(' | b')' | b'!')
    {
        return true;
    }
    KEYWORDS.iter().any(|kw| {
        pos >= kw.len()
            && &bytes[pos - kw.len()..pos] == *kw
            && (pos == kw.len()
                || !(bytes[pos - kw.len() - 1].is_ascii_alphanumeric()
                    || bytes[pos - kw.len() - 1] == b'_'))
    })
}

pub(super) fn at_shell_comment_start(
    bytes: &[u8],
    pos: usize,
    continued_boundary: Option<bool>,
) -> bool {
    if pos == 0 {
        continued_boundary.unwrap_or(true)
    } else {
        is_shell_comment_boundary(bytes[pos - 1])
    }
}

pub(super) fn match_shell_keyword(
    bytes: &[u8],
    pos: usize,
    kw: &[u8],
    continued_boundary: Option<bool>,
) -> bool {
    if !bytes[pos..].starts_with(kw) {
        return false;
    }
    let left_ok = if pos == 0 {
        continued_boundary.unwrap_or(true)
    } else {
        is_shell_word_boundary(bytes[pos - 1])
    };
    let right_ok = bytes
        .get(pos + kw.len())
        .is_none_or(|&b| is_shell_word_boundary(b));
    left_ok && right_ok
}

pub(super) fn find_backtick_comment_close(
    bytes: &[u8],
    mut pos: usize,
    escaped_close: bool,
) -> Option<(usize, usize, bool)> {
    while pos < bytes.len() {
        let rel = memchr2(b'\\', b'`', &bytes[pos..])?;
        let hit = pos + rel;
        if bytes[hit] == b'\\' {
            if escaped_close && bytes.get(hit + 1) == Some(&b'`') {
                return Some((hit, 2, false));
            }
            if hit + 1 < bytes.len() {
                pos = hit + 2;
            } else {
                return None;
            }
        } else {
            return Some((hit, 1, escaped_close));
        }
    }
    None
}

#[cfg(test)]
#[path = "../../tests/unit/scanner/shell_heredoc.rs"]
mod tests;
