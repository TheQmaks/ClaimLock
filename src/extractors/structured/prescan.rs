use std::fmt;
use std::io::{self, Write};

use serde_json::{Number as JsonNumber, Value as JsonValue};

use crate::errors::ClaimLockError;
use crate::extractors::{MAX_SNAPSHOT_BYTES, MAX_SNAPSHOT_LINES};

use super::{MAX_STRUCTURED_DEPTH, MAX_STRUCTURED_NODES};

pub(super) const MAX_XML_ATTRS_PER_ELEMENT: usize = 1_024;
pub(super) const MAX_XML_NAMESPACES: usize = 1_024;
pub(super) const MAX_XML_EQ_BYTES: usize = MAX_STRUCTURED_NODES * 2;
pub(super) const MAX_PRESCAN_TOKENS: usize = MAX_STRUCTURED_NODES * 3;

pub(super) fn node_limit_error(target_label: &str) -> ClaimLockError {
    ClaimLockError::broken_target(
        target_label,
        format!("structured config exceeds maximum node count of {MAX_STRUCTURED_NODES}"),
    )
}

pub(super) fn depth_limit_error(target_label: &str, format: &str) -> ClaimLockError {
    ClaimLockError::broken_target(
        target_label,
        format!("{format} nesting depth exceeds limit of {MAX_STRUCTURED_DEPTH}"),
    )
}

const fn is_ascii_ws(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\r' | b'\n')
}

pub(super) fn skip_while(bytes: &[u8], mut i: usize, pred: impl Fn(u8) -> bool) -> usize {
    while i < bytes.len() && pred(bytes[i]) {
        i += 1;
    }
    i
}

pub(super) fn skip_to_newline(bytes: &[u8], start: usize) -> usize {
    memchr::memchr2(b'\r', b'\n', &bytes[start..]).map_or(bytes.len(), |rel| start + rel)
}

pub(super) fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    let first = *needle.first()?;
    let mut offset = 0;
    while let Some(rel) = memchr::memchr(first, &haystack[offset..]) {
        let pos = offset + rel;
        if haystack[pos..].starts_with(needle) {
            return Some(pos);
        }
        offset = pos + 1;
    }
    None
}

// --- XML pre-scanner ---

#[derive(Default)]
struct XmlPrescanState {
    depth: usize,
    nodes: usize,
    namespaces: usize,
}

fn is_xmlns_attr(name: &[u8]) -> bool {
    name == b"xmlns" || name.starts_with(b"xmlns:")
}

fn skip_xml_until(bytes: &[u8], start: usize, delim: &[u8]) -> usize {
    find_subslice(&bytes[start..], delim).map_or(bytes.len(), |rel| start + rel + delim.len())
}

fn skip_xml_quoted(bytes: &[u8], start: usize) -> usize {
    let after = start + 1;
    memchr::memchr(bytes[start], &bytes[after..]).map_or(bytes.len(), |rel| after + rel + 1)
}

fn skip_xml_declaration(bytes: &[u8], mut i: usize) -> usize {
    let mut bracket_depth: usize = 0;
    while i < bytes.len() {
        if bytes[i..].starts_with(b"<!--") {
            i = skip_xml_until(bytes, i + 4, b"-->");
            continue;
        }
        match bytes[i] {
            b'"' | b'\'' => {
                i = skip_xml_quoted(bytes, i);
                continue;
            }
            b'[' => bracket_depth = bracket_depth.saturating_add(1),
            b']' => bracket_depth = bracket_depth.saturating_sub(1),
            b'>' if bracket_depth == 0 => return i + 1,
            _ => {}
        }
        i += 1;
    }
    bytes.len()
}

fn skip_xml_name(bytes: &[u8], start: usize) -> usize {
    skip_while(bytes, start, |b| {
        !is_ascii_ws(b) && !matches!(b, b'=' | b'>' | b'/' | b'<' | b'"' | b'\'')
    })
}

/// Visits every `name = "value"` attribute inside an XML start tag beginning at `lt_pos`.
/// Returns `(next_pos, self_closing)`. Returning `Err` from `on_attr` stops immediately.
fn visit_xml_start_tag<E>(
    bytes: &[u8],
    lt_pos: usize,
    mut on_attr: impl FnMut(&[u8], bool) -> Result<(), E>,
) -> Result<(usize, bool), E> {
    let mut i = skip_xml_name(bytes, lt_pos + 1);
    while i < bytes.len() {
        let next = skip_while(bytes, i, is_ascii_ws);
        let had_ws = next > i;
        i = next;
        if i >= bytes.len() {
            break;
        }
        match bytes[i] {
            b'>' => return Ok((i + 1, false)),
            b'/' if bytes.get(i + 1) == Some(&b'>') => return Ok((i + 2, true)),
            b'/' => i += 1,
            b'<' => break,
            b'"' | b'\'' => i = skip_xml_quoted(bytes, i),
            _ => {
                let name_end = skip_xml_name(bytes, i);
                let attr_name = &bytes[i..name_end];
                let eq_pos = skip_while(bytes, name_end, is_ascii_ws);
                if bytes.get(eq_pos) != Some(&b'=') {
                    i = if eq_pos == i { i + 1 } else { eq_pos };
                    continue;
                }
                i = skip_while(bytes, eq_pos + 1, is_ascii_ws);
                if matches!(bytes.get(i), Some(b'"' | b'\'')) {
                    i = skip_xml_quoted(bytes, i);
                }
                on_attr(attr_name, had_ws)?;
            }
        }
    }
    Ok((i, false))
}

fn record_xml_attr(
    attr_name: &[u8],
    had_ws: bool,
    attrs_on_elem: &mut usize,
    state: &mut XmlPrescanState,
    target_label: &str,
) -> Result<(), ClaimLockError> {
    if had_ws && is_xmlns_attr(attr_name) {
        state.namespaces += 1;
        if state.namespaces > MAX_XML_NAMESPACES {
            return Err(ClaimLockError::broken_target(
                target_label,
                format!("XML namespace declaration count exceeds limit of {MAX_XML_NAMESPACES}"),
            ));
        }
        return Ok(());
    }
    *attrs_on_elem += 1;
    if *attrs_on_elem > MAX_XML_ATTRS_PER_ELEMENT {
        return Err(ClaimLockError::broken_target(
            target_label,
            format!("XML element attribute count exceeds limit of {MAX_XML_ATTRS_PER_ELEMENT}"),
        ));
    }
    state.nodes += 1;
    if state.nodes > MAX_STRUCTURED_NODES {
        return Err(node_limit_error(target_label));
    }
    Ok(())
}

/// Zero-allocation linear pre-scan enforcing XML nesting depth, node count, per-element
/// attribute count, and document-wide namespace declaration count before `roxmltree` parses.
pub(super) fn prescan_xml_bounds(content: &str, target_label: &str) -> Result<(), ClaimLockError> {
    let bytes = content.as_bytes();
    // roxmltree preallocates `attributes` via `memchr(b'=').min(len / 5)` without clamping to
    // `nodes_limit`, committing ~14.4x virtual memory on `=`-heavy text/comments/CDATA.
    if bytes.len() / 5 > MAX_XML_EQ_BYTES
        && memchr::memchr_iter(b'=', bytes)
            .nth(MAX_XML_EQ_BYTES)
            .is_some()
    {
        return Err(ClaimLockError::broken_target(
            target_label,
            format!("XML '=' byte count exceeds preallocation safety limit of {MAX_XML_EQ_BYTES}"),
        ));
    }
    let mut state = XmlPrescanState::default();
    let mut i = 0;

    while let Some(rel) = memchr::memchr(b'<', &bytes[i..]) {
        i += rel;
        let rest = &bytes[i..];
        if rest.starts_with(b"<!--") {
            i = skip_xml_until(bytes, i + 4, b"-->");
        } else if rest.starts_with(b"<![CDATA[") {
            i = skip_xml_until(bytes, i + 9, b"]]>");
        } else if rest.starts_with(b"<?") {
            i = skip_xml_until(bytes, i + 2, b"?>");
        } else if rest.starts_with(b"<!") {
            i = skip_xml_declaration(bytes, i + 2);
        } else if rest.starts_with(b"</") {
            i = skip_xml_until(bytes, i + 2, b">");
            state.depth = state.depth.saturating_sub(1);
        } else if i + 1 < bytes.len() {
            let mut attrs_on_elem = 0;
            let (next, self_closing) = visit_xml_start_tag(bytes, i, |name, had_ws| {
                record_xml_attr(name, had_ws, &mut attrs_on_elem, &mut state, target_label)
            })?;
            i = next;
            state.nodes += 1;
            if state.nodes > MAX_STRUCTURED_NODES {
                return Err(node_limit_error(target_label));
            }
            let elem_depth = state.depth + 1;
            if elem_depth > MAX_STRUCTURED_DEPTH {
                return Err(depth_limit_error(target_label, "XML"));
            }
            if !self_closing {
                state.depth = elem_depth;
            }
        } else {
            break;
        }
    }
    Ok(())
}

/// Returns `true` when an XML element's raw start tag declares at least one `xmlns` attribute.
pub(super) fn xml_start_tag_has_xmlns(tag_bytes: &[u8]) -> bool {
    tag_bytes.starts_with(b"<")
        && visit_xml_start_tag(tag_bytes, 0, |name, had_ws| {
            if had_ws && is_xmlns_attr(name) {
                Err(())
            } else {
                Ok(())
            }
        })
        .is_err()
}

const MAX_PARSE_ERROR_BYTES: usize = 384;

fn line_col_at(content: &str, byte_offset: usize) -> (usize, usize) {
    let mut offset = byte_offset.min(content.len());
    while offset > 0 && !content.is_char_boundary(offset) {
        offset -= 1;
    }
    let prefix = &content[..offset];
    let line = memchr::memchr_iter(b'\n', prefix.as_bytes()).count() + 1;
    let line_start = memchr::memrchr(b'\n', prefix.as_bytes()).map_or(0, |pos| pos + 1);
    let col = prefix[line_start..].chars().count() + 1;
    (line, col)
}

fn truncate_utf8_message(message: &str, max_bytes: usize) -> String {
    if message.len() <= max_bytes {
        return message.to_owned();
    }
    let mut cut = max_bytes.saturating_sub(3);
    while cut > 0 && !message.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}...", &message[..cut])
}

pub(super) fn format_parse_error(prefix: &str, err: &impl fmt::Display) -> String {
    format!(
        "{prefix}: {}",
        truncate_utf8_message(&err.to_string(), MAX_PARSE_ERROR_BYTES)
    )
}

/// Formats a `toml::de::Error` without embedding raw source lines or caret underlines so
/// single-line megabyte TOML inputs cannot amplify error memory or CLI output.
pub(super) fn format_toml_error(mut err: toml::de::Error, content: &str) -> String {
    err.set_input(None);
    let msg = err.message().trim();
    let formatted = match err.span() {
        Some(span) => {
            let (line, col) = line_col_at(content, span.start);
            format!("line {line}, column {col}: {msg}")
        }
        None => msg.to_owned(),
    };
    truncate_utf8_message(&formatted, MAX_PARSE_ERROR_BYTES)
}

struct BoundedPrettyWriter {
    buf: Vec<u8>,
    newlines: usize,
    stopped: bool,
}

impl Write for BoundedPrettyWriter {
    fn write(&mut self, chunk: &[u8]) -> io::Result<usize> {
        if self.stopped {
            return Err(io::Error::other("snapshot limit reached"));
        }
        let need_bytes = (MAX_SNAPSHOT_BYTES + 1).saturating_sub(self.buf.len());
        let prefix = &chunk[..chunk.len().min(need_bytes)];
        if let Some(nl_idx) = memchr::memchr_iter(b'\n', prefix)
            .nth(MAX_SNAPSHOT_LINES.saturating_sub(self.newlines + 1))
        {
            self.buf.extend_from_slice(&chunk[..=nl_idx]);
            self.newlines = MAX_SNAPSHOT_LINES;
            self.stopped = true;
            return Err(io::Error::other("snapshot limit reached"));
        }
        if chunk.len() >= need_bytes {
            let mut take = need_bytes;
            while take < chunk.len() && (chunk[take] & 0b1100_0000) == 0b1000_0000 {
                take += 1;
            }
            self.buf.extend_from_slice(&chunk[..take]);
            self.stopped = true;
            return Err(io::Error::other("snapshot limit reached"));
        }
        self.newlines += memchr::memchr_iter(b'\n', prefix).count();
        self.buf.extend_from_slice(chunk);
        Ok(chunk.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(super) fn pretty_json_snapshot_prefix(value: &JsonValue) -> Option<String> {
    let mut writer = BoundedPrettyWriter {
        buf: Vec::with_capacity(MAX_SNAPSHOT_BYTES + 8),
        newlines: 0,
        stopped: false,
    };
    let res = serde_json::to_writer_pretty(&mut writer, value);
    if res.is_ok() || writer.stopped {
        String::from_utf8(writer.buf).ok()
    } else {
        None
    }
}

fn is_valid_json_number_syntax(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    let mut i = usize::from(bytes.first() == Some(&b'-'));
    match bytes.get(i) {
        Some(&b'0') => i += 1,
        Some(b'1'..=b'9') => {
            i += 1;
            while bytes.get(i).is_some_and(u8::is_ascii_digit) {
                i += 1;
            }
        }
        _ => return false,
    }
    if bytes.get(i) == Some(&b'.') {
        i += 1;
        if !bytes.get(i).is_some_and(u8::is_ascii_digit) {
            return false;
        }
        while bytes.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
    }
    if matches!(bytes.get(i), Some(b'e' | b'E')) {
        i += 1;
        if matches!(bytes.get(i), Some(b'+' | b'-')) {
            i += 1;
        }
        if !bytes.get(i).is_some_and(u8::is_ascii_digit) {
            return false;
        }
        while bytes.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
    }
    i == bytes.len()
}

pub(super) fn parse_canonical_json_number(raw: &str) -> Result<Option<JsonValue>, &'static str> {
    if !is_valid_json_number_syntax(raw) {
        return Ok(None);
    }
    if !raw.bytes().any(|b| matches!(b, b'.' | b'e' | b'E')) {
        if let Ok(u) = raw.parse::<u64>() {
            return Ok(Some(JsonValue::Number(JsonNumber::from(u))));
        }
        if let Ok(i) = raw.parse::<i64>() {
            return Ok(Some(JsonValue::Number(JsonNumber::from(i))));
        }
        let exact = serde_json::from_str::<JsonNumber>(raw).map_err(|_| "invalid JSON number")?;
        return Ok(Some(JsonValue::Number(exact)));
    }
    let f = raw.parse::<f64>().map_err(|_| "number out of range")?;
    if !f.is_finite() {
        return Err("number out of range");
    }
    Ok(Some(super::float_to_json(f)))
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/structured/prescan.rs"]
mod tests;
