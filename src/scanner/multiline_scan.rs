use memchr::{memchr, memchr2, memmem};

use super::php_strings::{scan_php_heredoc_close, try_open_php_heredoc};
use super::raw_strings::{
    is_raw_r_prefix, is_swift_multiline_open, scan_delimited_raw_close, try_open_sql_dollar_quote,
};
#[cfg(test)]
use super::shell_heredoc::{is_shell_standalone_arith_open, parse_shell_heredoc_operator};
use super::syntax_table::{
    COMMENT_DASH, COMMENT_HASH, COMMENT_SLASH, DART_RAW_PREFIX, GenericCommentSyntax,
    HASH_AFTER_SEMICOLON, HASH_NO_WHITESPACE_NEEDED, MultilineDialect, SWIFT_RAW_STRINGS,
    TripleQuoteMode, UrlSuppressMode,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ActiveMultiline {
    None,
    BlockComment {
        id: usize,
        depth: usize,
    },
    TripleEscaped(u8),
    TripleRaw(u8),
    QuoteBackslash(u8),
    SingleQuoteDoubled,
    DoubleQuoteDoubled,
    SqlEscapeString,
    CSharpInterp,
    CSharpVerbatimInterp,
    CSharpRaw {
        quote_count: usize,
        dollar_count: usize,
    },
    CSharpInterpFormat,
    SingleQuoteRaw,
    DelimitedRaw(String),
    PhpHeredoc(String),
    SwiftRaw {
        hashes: usize,
        triple: bool,
    },
    YamlBlockScalar {
        parent_indent: isize,
        block_indent: Option<usize>,
        max_blank_spaces: usize,
    },
}

#[derive(Clone, Copy)]
enum NeedleCache {
    Unknown,
    Found(usize),
    Exhausted,
}

impl NeedleCache {
    fn next_from(&mut self, bytes: &[u8], pos: usize, needle: &[u8]) -> Option<usize> {
        match *self {
            Self::Found(idx) if idx >= pos => return Some(idx),
            Self::Exhausted => return None,
            Self::Unknown | Self::Found(_) => {}
        }
        if let Some(rel) = memmem::find(&bytes[pos..], needle) {
            let abs = pos + rel;
            *self = Self::Found(abs);
            Some(abs)
        } else {
            *self = Self::Exhausted;
            None
        }
    }
}

pub(super) fn advance_block_comment(slice: &str, depth: &mut usize, nested: bool) -> Option<usize> {
    let bytes = slice.as_bytes();
    if !nested {
        let rel = memmem::find(bytes, b"*/")?;
        *depth = 0;
        return Some(rel + 2);
    }
    let mut pos = 0usize;
    let mut open_cache = NeedleCache::Unknown;
    let mut close_cache = NeedleCache::Unknown;
    while pos < bytes.len() {
        let next_open = open_cache.next_from(bytes, pos, b"/*");
        let next_close = close_cache.next_from(bytes, pos, b"*/");
        match (next_open, next_close) {
            (Some(o), Some(c)) if o < c => {
                *depth += 1;
                pos = o + 2;
            }
            (_, Some(c)) => {
                *depth -= 1;
                pos = c + 2;
                if *depth == 0 {
                    return Some(pos);
                }
            }
            (Some(o), None) => {
                *depth += 1;
                pos = o + 2;
            }
            (None, None) => return None,
        }
    }
    None
}

pub(super) fn try_open_dialect_delimited(
    line: &str,
    pos: usize,
    syntax: GenericCommentSyntax,
    code_outside: &mut String,
) -> Option<(ActiveMultiline, usize)> {
    match (syntax.multiline(), line.as_bytes()[pos]) {
        (MultilineDialect::Sql, b'$') => {
            let (close_seq, next) = try_open_sql_dollar_quote(line, pos, code_outside)?;
            Some((ActiveMultiline::DelimitedRaw(close_seq), next))
        }
        (MultilineDialect::Php, b'<') => {
            let (label, next) = try_open_php_heredoc(line, pos, code_outside)?;
            Some((ActiveMultiline::PhpHeredoc(label), next))
        }
        _ => None,
    }
}

pub(super) fn try_open_triple_quote(
    bytes: &[u8],
    pos: usize,
    quote: u8,
    syntax: GenericCommentSyntax,
    code_outside: &mut String,
) -> Option<(ActiveMultiline, usize)> {
    if !bytes[pos..].starts_with(&[quote, quote, quote]) {
        return None;
    }
    let next_mode = if syntax.multiline() == MultilineDialect::Toml {
        if quote == b'"' {
            ActiveMultiline::TripleEscaped(b'"')
        } else {
            ActiveMultiline::TripleRaw(b'\'')
        }
    } else if quote == b'"' && syntax.has(SWIFT_RAW_STRINGS) {
        if !is_swift_multiline_open(bytes, pos) {
            return None;
        }
        ActiveMultiline::SwiftRaw {
            hashes: 0,
            triple: true,
        }
    } else {
        match (quote, syntax.triple_quotes()) {
            (b'"', TripleQuoteMode::RawDouble) => ActiveMultiline::TripleRaw(b'"'),
            (b'"', TripleQuoteMode::EscapedDouble | TripleQuoteMode::EscapedDoubleAndSingle)
            | (b'\'', TripleQuoteMode::EscapedDoubleAndSingle) => {
                if syntax.has(DART_RAW_PREFIX) && is_raw_r_prefix(bytes, pos) {
                    ActiveMultiline::TripleRaw(quote)
                } else {
                    ActiveMultiline::TripleEscaped(quote)
                }
            }
            _ => return None,
        }
    };
    let ch = char::from(quote);
    for _ in 0..3 {
        code_outside.push(ch);
    }
    Some((next_mode, pos + 3))
}

pub(super) fn scan_triple_escaped_close(
    line: &str,
    mut pos: usize,
    quote: u8,
    allow_extra_quotes: bool,
    out: &mut String,
) -> Option<usize> {
    let bytes = line.as_bytes();
    let needle = [quote, quote, quote];
    while pos < bytes.len() {
        let Some(rel) = memchr2(b'\\', quote, &bytes[pos..]) else {
            out.push_str(&line[pos..]);
            return None;
        };
        let hit = pos + rel;
        out.push_str(&line[pos..hit]);
        if bytes[hit] == b'\\' {
            if hit + 1 < bytes.len()
                && let Some(escaped) = line[hit + 1..].chars().next()
            {
                out.push('\\');
                out.push(escaped);
                pos = hit + 1 + escaped.len_utf8();
            } else {
                out.push('\\');
                return None;
            }
        } else if bytes[hit..].starts_with(&needle) {
            let extra = if allow_extra_quotes {
                bytes[hit + 3..]
                    .iter()
                    .take(2)
                    .take_while(|&&b| b == quote)
                    .count()
            } else {
                0
            };
            let end = hit + 3 + extra;
            out.push_str(&line[hit..end]);
            return Some(end);
        } else {
            out.push(char::from(quote));
            pos = hit + 1;
        }
    }
    None
}

pub(super) fn scan_triple_raw_close(
    line: &str,
    pos: usize,
    quote: u8,
    allow_extra_quotes: bool,
    out: &mut String,
) -> Option<usize> {
    let bytes = line.as_bytes();
    let needle = [quote, quote, quote];
    let Some(rel) = memmem::find(&bytes[pos..], &needle) else {
        out.push_str(&line[pos..]);
        return None;
    };
    let hit = pos + rel;
    let extra = if allow_extra_quotes {
        bytes[hit + 3..]
            .iter()
            .take(2)
            .take_while(|&&b| b == quote)
            .count()
    } else {
        0
    };
    let end = hit + 3 + extra;
    out.push_str(&line[pos..end]);
    Some(end)
}

pub(super) fn scan_backslash_quote_close(
    line: &str,
    mut pos: usize,
    quote: u8,
    out: &mut String,
) -> Option<usize> {
    let bytes = line.as_bytes();
    while pos < bytes.len() {
        let Some(rel) = memchr2(b'\\', quote, &bytes[pos..]) else {
            out.push_str(&line[pos..]);
            return None;
        };
        let hit = pos + rel;
        out.push_str(&line[pos..hit]);
        if bytes[hit] == b'\\' {
            if hit + 1 < bytes.len()
                && let Some(escaped) = line[hit + 1..].chars().next()
            {
                out.push('\\');
                out.push(escaped);
                pos = hit + 1 + escaped.len_utf8();
            } else {
                out.push('\\');
                return None;
            }
        } else {
            out.push(char::from(quote));
            return Some(hit + 1);
        }
    }
    None
}

pub(super) fn scan_doubled_quote_close(
    line: &str,
    mut pos: usize,
    quote: u8,
    out: &mut String,
) -> Option<usize> {
    let bytes = line.as_bytes();
    let q_ch = char::from(quote);
    while pos < bytes.len() {
        let Some(rel) = memchr(quote, &bytes[pos..]) else {
            out.push_str(&line[pos..]);
            return None;
        };
        let hit = pos + rel;
        out.push_str(&line[pos..hit]);
        if bytes.get(hit + 1) == Some(&quote) {
            out.push(q_ch);
            out.push(q_ch);
            pos = hit + 2;
        } else {
            out.push(q_ch);
            return Some(hit + 1);
        }
    }
    None
}

/// Scans PostgreSQL `E'...'` / `e'...'` escape strings supporting both `\'` / `\\` backslash
/// escapes and `''` doubled single quotes across lines.
pub(super) fn scan_sql_escape_string_close(
    line: &str,
    mut pos: usize,
    out: &mut String,
) -> Option<usize> {
    let bytes = line.as_bytes();
    while pos < bytes.len() {
        let Some(rel) = memchr2(b'\\', b'\'', &bytes[pos..]) else {
            out.push_str(&line[pos..]);
            return None;
        };
        let hit = pos + rel;
        out.push_str(&line[pos..hit]);
        if bytes[hit] == b'\\' {
            if hit + 1 < bytes.len()
                && let Some(escaped) = line[hit + 1..].chars().next()
            {
                out.push('\\');
                out.push(escaped);
                pos = hit + 1 + escaped.len_utf8();
            } else {
                out.push('\\');
                return None;
            }
        } else if bytes.get(hit + 1) == Some(&b'\'') {
            out.push('\'');
            out.push('\'');
            pos = hit + 2;
        } else {
            out.push('\'');
            return Some(hit + 1);
        }
    }
    None
}

pub(super) enum QuoteCloseOutcome {
    Closed {
        end: usize,
        json_like: bool,
        dotenv: bool,
    },
    Unclosed,
}

/// Advances an active multiline quote mode (`TripleEscaped`, `TripleRaw`, `QuoteBackslash`,
/// `SingleQuoteRaw`, `SingleQuoteDoubled`, `DoubleQuoteDoubled`, `SqlEscapeString`).
pub(super) fn step_multiline_quote_close(
    mode: &ActiveMultiline,
    line: &str,
    pos: usize,
    syntax: GenericCommentSyntax,
    code_outside: &mut String,
) -> QuoteCloseOutcome {
    let bytes = line.as_bytes();
    let (end, json_like, dotenv) = match *mode {
        ActiveMultiline::TripleEscaped(q) => {
            let allow_extra = syntax.multiline() == MultilineDialect::Toml;
            let Some(end) = scan_triple_escaped_close(line, pos, q, allow_extra, code_outside)
            else {
                return QuoteCloseOutcome::Unclosed;
            };
            (end, false, false)
        }
        ActiveMultiline::TripleRaw(q) => {
            let allow_extra = !syntax.has(DART_RAW_PREFIX);
            let Some(end) = scan_triple_raw_close(line, pos, q, allow_extra, code_outside) else {
                return QuoteCloseOutcome::Unclosed;
            };
            (end, false, false)
        }
        ActiveMultiline::QuoteBackslash(q) => {
            let Some(end) = scan_backslash_quote_close(line, pos, q, code_outside) else {
                return QuoteCloseOutcome::Unclosed;
            };
            (
                end,
                syntax.multiline() == MultilineDialect::Yaml,
                syntax.multiline() == MultilineDialect::Dotenv,
            )
        }
        ActiveMultiline::SingleQuoteRaw => {
            let Some(rel) = memchr(b'\'', &bytes[pos..]) else {
                code_outside.push_str(&line[pos..]);
                return QuoteCloseOutcome::Unclosed;
            };
            let end = pos + rel + 1;
            code_outside.push_str(&line[pos..end]);
            (end, false, syntax.multiline() == MultilineDialect::Dotenv)
        }
        ActiveMultiline::SingleQuoteDoubled => {
            let Some(end) = scan_doubled_quote_close(line, pos, b'\'', code_outside) else {
                return QuoteCloseOutcome::Unclosed;
            };
            (end, syntax.multiline() == MultilineDialect::Yaml, false)
        }
        ActiveMultiline::DoubleQuoteDoubled => {
            let Some(end) = scan_doubled_quote_close(line, pos, b'"', code_outside) else {
                return QuoteCloseOutcome::Unclosed;
            };
            (end, false, false)
        }
        ActiveMultiline::SqlEscapeString => {
            let Some(end) = scan_sql_escape_string_close(line, pos, code_outside) else {
                return QuoteCloseOutcome::Unclosed;
            };
            (end, false, false)
        }
        ActiveMultiline::DelimitedRaw(ref close_seq) => {
            let Some(end) = scan_delimited_raw_close(line, pos, close_seq, code_outside) else {
                return QuoteCloseOutcome::Unclosed;
            };
            (end, false, false)
        }
        ActiveMultiline::PhpHeredoc(ref label) => {
            let Some(end) = scan_php_heredoc_close(line, pos, label, code_outside) else {
                return QuoteCloseOutcome::Unclosed;
            };
            (end, false, false)
        }
        _ => {
            return QuoteCloseOutcome::Closed {
                end: pos,
                json_like: false,
                dotenv: false,
            };
        }
    };
    QuoteCloseOutcome::Closed {
        end,
        json_like,
        dotenv,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct SingleLineQuote {
    pub(super) quote: u8,
    pub(super) backslash_escape: bool,
    pub(super) escaped: bool,
}

pub(super) fn step_single_line_quote(
    line: &str,
    pos: usize,
    mut q: SingleLineQuote,
    c_splice_pos: Option<usize>,
    single_line_quote: &mut Option<SingleLineQuote>,
    code_outside: &mut String,
) -> usize {
    let bytes = line.as_bytes();
    if c_splice_pos == Some(pos) {
        code_outside.push_str(&line[pos..]);
        return bytes.len();
    }
    if q.escaped {
        q.escaped = false;
        *single_line_quote = Some(q);
        let ch = line[pos..].chars().next().unwrap_or(' ');
        code_outside.push(ch);
        return pos + ch.len_utf8();
    }
    let b = bytes[pos];
    if b == b'\\' && q.backslash_escape {
        q.escaped = true;
        *single_line_quote = Some(q);
        code_outside.push('\\');
        return pos + 1;
    }
    if b == q.quote {
        *single_line_quote = None;
    }
    let ch = line[pos..].chars().next().unwrap_or(' ');
    code_outside.push(ch);
    pos + ch.len_utf8()
}

const KNOWN_URL_SCHEMES: &[&[u8]] = &[
    b"http",
    b"https",
    b"ftp",
    b"ftps",
    b"ws",
    b"wss",
    b"file",
    b"ssh",
    b"git",
    b"sftp",
    b"s3",
    b"gs",
    b"tcp",
    b"udp",
    b"unix",
    b"jdbc",
    b"postgres",
    b"postgresql",
    b"mysql",
    b"redis",
    b"rediss",
    b"mongodb",
    b"amqp",
    b"amqps",
    b"kafka",
    b"grpc",
    b"grpcs",
    b"ldap",
    b"ldaps",
    b"oci",
    b"docker",
    b"smb",
    b"nfs",
    b"hdfs",
    b"az",
    b"abfs",
    b"abfss",
    b"nats",
    b"mqtt",
    b"mqtts",
    b"coap",
    b"ipfs",
    b"ipns",
    b"svn",
    b"hg",
    b"bzr",
    b"chrome",
    b"vscode",
    b"about",
    b"blob",
    b"data",
];

/// Returns the byte index of the trailing ISO C11 §5.1.1.2 / C++20 `[lex.phases]` Phase 2
/// line-splice backslash immediately preceding EOL (ignoring a trailing `\r`). Phase 2 splices
/// EVERY trailing `\` regardless of backslash count parity.
pub(super) fn c_splice_backslash_pos(bytes: &[u8]) -> Option<usize> {
    let eff_len = bytes.strip_suffix(b"\r").map_or(bytes.len(), <[u8]>::len);
    eff_len.checked_sub(1).filter(|&i| bytes[i] == b'\\')
}

pub(super) fn line_ends_with_c_splice(bytes: &[u8]) -> bool {
    c_splice_backslash_pos(bytes).is_some()
}

/// Strips the single Phase 2 trailing line-splice backslash (and optional `\r`), leaving any
/// preceding backslashes intact.
pub(super) fn strip_c_splice_suffix(line: &str) -> Option<&str> {
    let trimmed_cr = line.strip_suffix('\r').unwrap_or(line);
    trimmed_cr.strip_suffix('\\')
}

/// Returns `true` when `bytes` ends with `*` followed by a single Phase 2 splice backslash (`*\`
/// or `*\r`, NOT `*\\` where a surviving `\` sits between `*` and `/`).
pub(super) fn slice_ends_with_spliced_star(bytes: &[u8]) -> bool {
    let trimmed = bytes.strip_suffix(b"\r").unwrap_or(bytes);
    trimmed.ends_with(b"*\\")
}

/// Returns `true` when `bytes[idx..]` is solely a single C/C++ splice backslash (`\` or `\\\r`).
pub(super) fn is_c_splice_eol_tail(bytes: &[u8], idx: usize) -> bool {
    matches!(&bytes[idx..], b"\\" | b"\\\r")
}

pub(super) fn should_suppress_spliced_url_slash(
    bytes: &[u8],
    pos: usize,
    mode: UrlSuppressMode,
    line_is_c_preprocessor: bool,
) -> bool {
    let enabled = match mode {
        UrlSuppressMode::Always => true,
        UrlSuppressMode::PreprocessorOnly => line_is_c_preprocessor,
        UrlSuppressMode::Never => false,
    };
    enabled && pos > 0 && bytes[pos - 1] == b':' && is_url_scheme_before_colon(bytes, pos - 1)
}

pub(super) fn is_c_preprocessor_line(bytes: &[u8]) -> bool {
    bytes
        .iter()
        .find(|&&b| !matches!(b, b' ' | b'\t'))
        .is_some_and(|&b| b == b'#')
}

fn should_suppress_url_scheme(
    bytes: &[u8],
    pos: usize,
    mode: UrlSuppressMode,
    line_is_c_preprocessor: bool,
) -> bool {
    let enabled = match mode {
        UrlSuppressMode::Always => true,
        UrlSuppressMode::PreprocessorOnly => line_is_c_preprocessor,
        UrlSuppressMode::Never => false,
    };
    enabled
        && pos > 0
        && bytes[pos - 1] == b':'
        && bytes.get(pos + 2).is_some_and(|n| !n.is_ascii_whitespace())
        && is_url_scheme_before_colon(bytes, pos - 1)
}

fn is_url_scheme_before_colon(bytes: &[u8], colon_idx: usize) -> bool {
    let mut start = colon_idx;
    while start > 0 {
        let b = bytes[start - 1];
        if b.is_ascii_alphanumeric() || matches!(b, b'+' | b'.' | b'-') {
            start -= 1;
        } else {
            break;
        }
    }
    if start == colon_idx || (start > 0 && bytes[start - 1] == b'_') {
        return false;
    }
    if !bytes[start].is_ascii_alphabetic() {
        return false;
    }
    let scheme = &bytes[start..colon_idx];
    scheme.iter().any(|&b| matches!(b, b'+' | b'-' | b'.'))
        || KNOWN_URL_SCHEMES
            .iter()
            .any(|known| scheme.eq_ignore_ascii_case(known))
}

pub(super) fn is_generic_line_comment_start(
    bytes: &[u8],
    pos: usize,
    syntax: GenericCommentSyntax,
    line_is_c_preprocessor: bool,
    dotenv_after_quote: bool,
) -> bool {
    let b = bytes[pos];
    if syntax.has(COMMENT_HASH)
        && b == b'#'
        && (syntax.has(HASH_NO_WHITESPACE_NEEDED)
            || pos == 0
            || bytes[pos - 1].is_ascii_whitespace()
            || (syntax.has(HASH_AFTER_SEMICOLON) && bytes[pos - 1] == b';')
            || dotenv_after_quote)
    {
        return true;
    }
    if syntax.has(COMMENT_SLASH)
        && b == b'/'
        && bytes.get(pos + 1) == Some(&b'/')
        && !should_suppress_url_scheme(bytes, pos, syntax.url_suppress(), line_is_c_preprocessor)
    {
        return true;
    }
    syntax.has(COMMENT_DASH)
        && b == b'-'
        && bytes.get(pos + 1) == Some(&b'-')
        && (syntax.multiline() == MultilineDialect::Sql
            || ((pos == 0 || bytes[pos - 1].is_ascii_whitespace())
                && (pos + 2 == bytes.len()
                    || bytes[pos + 2].is_ascii_whitespace()
                    || bytes[pos + 2] == b'-')))
}

#[cfg(test)]
#[path = "../../tests/unit/scanner/multiline_scan.rs"]
mod tests;
