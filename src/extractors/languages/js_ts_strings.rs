#[cfg(test)]
pub(super) fn is_js_default_export_name(raw: &str) -> bool {
    decode_js_string_literal(raw) == "default"
}

/// Decodes a quoted JS/TS string literal (ES2022 `ModuleExportName` escapes included);
/// returns unquoted text trimmed verbatim.
pub(crate) fn decode_js_string_literal(raw: &str) -> String {
    let t = raw.trim();
    let Some(first) = t.as_bytes().first().copied() else {
        return String::new();
    };
    if !matches!(first, b'"' | b'\'' | b'`') || t.len() < 2 || t.as_bytes().last() != Some(&first) {
        return t.to_owned();
    }
    let inner = &t[1..t.len() - 1];
    if !inner.contains('\\') {
        return inner.to_owned();
    }
    decode_js_escapes(inner)
}

fn decode_js_escapes(inner: &str) -> String {
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.char_indices().peekable();
    while let Some((idx, ch)) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        let Some(&(esc_idx, esc)) = chars.peek() else {
            out.push('\\');
            break;
        };
        match esc {
            'n' => {
                chars.next();
                out.push('\n');
            }
            'r' => {
                chars.next();
                out.push('\r');
            }
            't' => {
                chars.next();
                out.push('\t');
            }
            'b' => {
                chars.next();
                out.push('\u{0008}');
            }
            'f' => {
                chars.next();
                out.push('\u{000C}');
            }
            'v' => {
                chars.next();
                out.push('\u{000B}');
            }
            '0' => {
                chars.next();
                out.push('\0');
            }
            '\n' | '\u{2028}' | '\u{2029}' => {
                chars.next();
            }
            '\r' => {
                chars.next();
                if chars.peek().is_some_and(|&(_, next)| next == '\n') {
                    chars.next();
                }
            }
            'x' => {
                if let Some((decoded, rest_start)) = parse_hex_escape(&inner[esc_idx + 1..], 2) {
                    out.push(decoded);
                    advance_to(&mut chars, esc_idx + 1 + rest_start);
                } else {
                    out.push('\\');
                    out.push(esc);
                    chars.next();
                }
            }
            'u' => {
                let after_u = esc_idx + 1;
                if let Some((decoded, consumed)) = parse_unicode_escape(&inner[after_u..]) {
                    out.push(decoded);
                    advance_to(&mut chars, after_u + consumed);
                } else {
                    // Preserve malformed/truncated/lone-surrogate escapes verbatim so callers fail safe.
                    let end = inner[after_u..]
                        .find('\\')
                        .map_or(inner.len(), |off| after_u + off);
                    out.push_str(&inner[idx..end]);
                    advance_to(&mut chars, end);
                }
            }
            _ => {
                chars.next();
                out.push(esc);
            }
        }
    }
    out
}

fn advance_to(chars: &mut std::iter::Peekable<std::str::CharIndices<'_>>, target_idx: usize) {
    while chars.peek().is_some_and(|&(i, _)| i < target_idx) {
        chars.next();
    }
}

fn parse_hex_escape(s: &str, digits: usize) -> Option<(char, usize)> {
    let hex = s.get(..digits)?;
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let val = u32::from_str_radix(hex, 16).ok()?;
    char::from_u32(val).map(|c| (c, digits))
}

fn parse_single_unicode_unit(s: &str) -> Option<(u32, usize)> {
    if let Some(rest) = s.strip_prefix('{') {
        let mut val = 0u32;
        for (hex_len, &b) in rest.as_bytes().iter().enumerate() {
            let d = match b {
                b'0'..=b'9' => u32::from(b - b'0'),
                b'a'..=b'f' => u32::from(b - b'a' + 10),
                b'A'..=b'F' => u32::from(b - b'A' + 10),
                b'}' if hex_len > 0 => return Some((val, hex_len + 2)),
                _ => return None,
            };
            val = val.checked_mul(16)?.checked_add(d)?;
            if val > 0x10_FFFF {
                return None;
            }
        }
        return None;
    }
    let hex = s.get(..4)?;
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(hex, 16).ok().map(|unit| (unit, 4))
}

fn parse_unicode_escape(s: &str) -> Option<(char, usize)> {
    let (unit, len) = parse_single_unicode_unit(s)?;
    if (0xD800..=0xDBFF).contains(&unit) {
        let tail = s.get(len..)?.strip_prefix("\\u")?;
        let (lo, lo_len) = parse_single_unicode_unit(tail)?;
        if !(0xDC00..=0xDFFF).contains(&lo) {
            return None;
        }
        let combined = 0x10000 + ((unit - 0xD800) << 10) + (lo - 0xDC00);
        return char::from_u32(combined).map(|c| (c, len + 2 + lo_len));
    }
    char::from_u32(unit).map(|c| (c, len))
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/languages/js_ts_strings.rs"]
mod tests;
