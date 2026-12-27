use std::collections::HashSet;

use super::prescan::{find_subslice, skip_to_newline, skip_while};

pub(super) const KEY_HASH_ROOT: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0100_0000_01b3;
/// Bounds exact per-prefix array-of-tables tracking memory; overflow fails closed to bitmasks.
const MAX_TRACKED_AOT_PREFIXES: usize = 4_096;

/// Tracks array-of-tables (`[[...]]`) prefixes per canonical path so unrelated headers never cause
/// false depth rejections, while malformed keys or `> MAX_TRACKED_AOT_PREFIXES` fail closed.
#[derive(Default)]
pub(super) struct AotTracker {
    prefixes: HashSet<u64>,
    fallback_mask: u128,
    any_mask: u128,
}

impl AotTracker {
    pub(super) fn record(&mut self, prefix_hash: Option<u64>, seg_idx: usize) {
        if seg_idx < 128 {
            self.any_mask |= 1u128 << seg_idx;
        }
        if let Some(hash) = prefix_hash {
            if self.prefixes.contains(&hash) {
                return;
            }
            if self.prefixes.len() < MAX_TRACKED_AOT_PREFIXES {
                self.prefixes.insert(hash);
                return;
            }
        }
        if seg_idx < 128 {
            self.fallback_mask |= 1u128 << seg_idx;
        }
    }

    pub(super) fn is_aot_prefix(&self, prefix_hash: Option<u64>, seg_idx: usize) -> bool {
        let mask = if prefix_hash.is_some() {
            self.fallback_mask
        } else {
            self.any_mask
        };
        let mask_hit = seg_idx < 128 && ((mask >> seg_idx) & 1) != 0;
        mask_hit || prefix_hash.is_some_and(|h| self.prefixes.contains(&h))
    }

    pub(super) const fn any_count_up_to(&self, count: usize) -> usize {
        if count == 0 {
            return 0;
        }
        let clamped = if count >= 128 {
            u128::MAX
        } else {
            (1u128 << count) - 1
        };
        (self.any_mask & clamped).count_ones() as usize
    }
}

const fn fnv_byte(h: u64, byte: u8) -> u64 {
    (h ^ (byte as u64)).wrapping_mul(FNV_PRIME)
}

fn fnv_bytes(mut h: u64, bytes: &[u8]) -> u64 {
    for &byte in bytes {
        h = fnv_byte(h, byte);
    }
    h
}

pub(super) fn hash_empty_key_segment(parent: Option<u64>) -> Option<u64> {
    parent.map(|h| fnv_byte(fnv_byte(h, 0xFF), 0xFE))
}

fn decode_hex_escape(bytes: &[u8], start: usize, digits: usize) -> Option<(char, usize)> {
    let end = start.checked_add(digits)?;
    let slice = bytes.get(start..end)?;
    let mut code: u32 = 0;
    for &byte in slice {
        let nibble = match byte {
            b'0'..=b'9' => u32::from(byte - b'0'),
            b'a'..=b'f' => u32::from(byte - b'a') + 10,
            b'A'..=b'F' => u32::from(byte - b'A') + 10,
            _ => return None,
        };
        code = (code << 4) | nibble;
    }
    char::from_u32(code).map(|ch| (ch, end))
}

fn decode_basic_escape(raw: &[u8], backslash_pos: usize, h: u64) -> Option<(u64, usize)> {
    let esc = *raw.get(backslash_pos + 1)?;
    let single = match esc {
        b'b' => Some(0x08),
        b'e' => Some(0x1B),
        b'f' => Some(0x0C),
        b'n' => Some(b'\n'),
        b'r' => Some(b'\r'),
        b't' => Some(b'\t'),
        b'"' => Some(b'"'),
        b'\\' => Some(b'\\'),
        _ => None,
    };
    if let Some(byte) = single {
        return Some((fnv_byte(h, byte), backslash_pos + 2));
    }
    let digits = match esc {
        b'x' => 2,
        b'u' => 4,
        b'U' => 8,
        _ => return None,
    };
    let (ch, next) = decode_hex_escape(raw, backslash_pos + 2, digits)?;
    let mut buf = [0u8; 4];
    Some((fnv_bytes(h, ch.encode_utf8(&mut buf).as_bytes()), next))
}

fn hash_basic_string_key(mut h: u64, raw: &[u8]) -> Option<u64> {
    if raw.first() != Some(&b'"') {
        return None;
    }
    let mut i = 1;
    while i < raw.len() {
        match raw[i] {
            b'"' => return (i + 1 == raw.len()).then_some(h),
            b'\\' => (h, i) = decode_basic_escape(raw, i, h)?,
            byte => {
                h = fnv_byte(h, byte);
                i += 1;
            }
        }
    }
    None
}

/// Decodes a valid TOML key segment (`Atom`, single-line `'...'`, or single-line `"..."` with
/// TOML 1.1 escapes) directly into a prefix-free 64-bit FNV-1a chain hash without allocating.
/// Returns `None` for invalid/malformed keys (multiline strings, unclosed quotes, bad escapes)
/// so callers fail closed to conservative depth tracking.
pub(super) fn hash_toml_key_segment(parent: Option<u64>, tok: TomlTok, raw: &[u8]) -> Option<u64> {
    let start = fnv_byte(parent?, 0xFF);
    let body = match tok {
        TomlTok::Atom => fnv_bytes(start, raw),
        TomlTok::String => {
            if raw.starts_with(b"\"\"\"") || raw.starts_with(b"'''") {
                return None;
            }
            if raw.starts_with(b"'") {
                if raw.len() < 2 || !raw.ends_with(b"'") {
                    return None;
                }
                fnv_bytes(start, &raw[1..raw.len() - 1])
            } else {
                hash_basic_string_key(start, raw)?
            }
        }
        _ => return None,
    };
    Some(fnv_byte(body, 0xFE))
}

fn consume_extra_quotes(bytes: &[u8], i: usize, quote: u8) -> usize {
    i + bytes[i..]
        .iter()
        .take(2)
        .take_while(|&&b| b == quote)
        .count()
}

fn skip_toml_escape(bytes: &[u8], backslash_pos: usize) -> usize {
    let next = backslash_pos + 1;
    next + usize::from(matches!(bytes.get(next), Some(b'\\' | b'"')))
}

fn skip_toml_basic_string(bytes: &[u8], start: usize) -> usize {
    let mut i = start + 1;
    while let Some(rel) = memchr::memchr3(b'"', b'\\', b'\n', &bytes[i..]) {
        i += rel;
        match bytes[i] {
            b'"' => return i + 1,
            b'\\' => i = skip_toml_escape(bytes, i),
            // Single-line basic strings terminate on newline during toml_parser error recovery.
            b'\n' => return i,
            _ => i += 1,
        }
    }
    bytes.len()
}

fn skip_toml_ml_basic_string(bytes: &[u8], start: usize) -> usize {
    let mut i = start + 3;
    while let Some(rel) = memchr::memchr2(b'"', b'\\', &bytes[i..]) {
        i += rel;
        if bytes[i] == b'\\' {
            i = skip_toml_escape(bytes, i);
        } else if bytes[i..].starts_with(b"\"\"\"") {
            // TOML allows 0..=2 content quotes immediately preceding the closing `"""`.
            return consume_extra_quotes(bytes, i + 3, b'"');
        } else {
            i += 1;
        }
    }
    bytes.len()
}

fn skip_toml_string(bytes: &[u8], start: usize) -> usize {
    let tail = &bytes[start..];
    if bytes[start] == b'"' {
        return if tail.starts_with(b"\"\"\"") {
            skip_toml_ml_basic_string(bytes, start)
        } else {
            skip_toml_basic_string(bytes, start)
        };
    }
    if tail.starts_with(b"'''") {
        let after = start + 3;
        return find_subslice(&bytes[after..], b"'''").map_or(bytes.len(), |rel| {
            consume_extra_quotes(bytes, after + rel + 3, b'\'')
        });
    }
    let after = start + 1;
    memchr::memchr2(b'\'', b'\n', &bytes[after..]).map_or(bytes.len(), |rel| {
        let pos = after + rel;
        pos + usize::from(bytes[pos] == b'\'')
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TomlTok {
    Dot,
    Equals,
    Comma,
    LBracket,
    RBracket,
    LBrace,
    RBrace,
    Ws,
    Comment,
    Newline,
    String,
    Atom,
    Eof,
}

#[derive(Clone, Copy)]
pub(super) struct TomlLexer<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> TomlLexer<'a> {
    pub(super) fn new(content: &'a str) -> Self {
        let raw = content.as_bytes();
        Self {
            bytes: raw.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(raw),
            pos: 0,
        }
    }

    /// Mirrors `toml_parser::lexer::process_token` byte-for-byte without allocating a token Vec.
    pub(super) fn next_raw_span(&mut self) -> (TomlTok, &'a [u8]) {
        let start = self.pos;
        let Some(&byte) = self.bytes.get(start) else {
            return (TomlTok::Eof, &[]);
        };
        let (tok, next) = match byte {
            b'.' => (TomlTok::Dot, start + 1),
            b'=' => (TomlTok::Equals, start + 1),
            b',' => (TomlTok::Comma, start + 1),
            b'[' => (TomlTok::LBracket, start + 1),
            b']' => (TomlTok::RBracket, start + 1),
            b'{' => (TomlTok::LBrace, start + 1),
            b'}' => (TomlTok::RBrace, start + 1),
            b'\n' => (TomlTok::Newline, start + 1),
            b' ' | b'\t' => (
                TomlTok::Ws,
                skip_while(self.bytes, start + 1, |b| matches!(b, b' ' | b'\t')),
            ),
            b'#' => (TomlTok::Comment, skip_to_newline(self.bytes, start + 1)),
            b'\r' => (
                TomlTok::Newline,
                start + 1 + usize::from(self.bytes.get(start + 1) == Some(&b'\n')),
            ),
            b'\'' | b'"' => (TomlTok::String, skip_toml_string(self.bytes, start)),
            _ => (
                // Matches `toml_parser::lexer::lex_atom`'s `TOKEN_START` (quotes stay inside atoms).
                TomlTok::Atom,
                skip_while(self.bytes, start + 1, |b| !b".=,[]{} \t#\r\n".contains(&b)),
            ),
        };
        self.pos = next;
        (tok, &self.bytes[start..next])
    }

    pub(super) fn next_raw(&mut self) -> TomlTok {
        self.next_raw_span().0
    }

    pub(super) fn peek(&self) -> TomlTok {
        let mut copy = *self;
        copy.next_raw()
    }

    pub(super) fn peek_second(&self) -> TomlTok {
        let mut copy = *self;
        let _ = copy.next_raw();
        copy.next_raw()
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/structured/toml_lexer.rs"]
mod tests;
