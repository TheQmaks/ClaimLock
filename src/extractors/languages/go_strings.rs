/// Decodes a Go string literal (`"..."` interpreted string or `` `...` `` raw string) per the
/// Go language specification. Raw strings are returned verbatim (with `\r` discarded per spec);
/// interpreted strings unescape `\xHH`, `\uHHHH`, `\UHHHHHHHH`, `\ooo`, and single-char escapes.
pub(crate) fn decode_go_string_literal(raw: &str) -> String {
    let t = raw.trim();
    let Some(&first) = t.as_bytes().first() else {
        return String::new();
    };
    if t.len() < 2 || t.as_bytes().last() != Some(&first) {
        return t.to_owned();
    }
    let inner = &t[1..t.len() - 1];
    match first {
        b'`' => {
            if inner.contains('\r') {
                inner.replace('\r', "")
            } else {
                inner.to_owned()
            }
        }
        b'"' => {
            if inner.contains('\\') {
                decode_go_interpreted_escapes(inner)
            } else {
                inner.to_owned()
            }
        }
        _ => t.to_owned(),
    }
}

fn decode_go_interpreted_escapes(inner: &str) -> String {
    let bytes = inner.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] != b'\\' {
            out.push(bytes[i]);
            i += 1;
            continue;
        }
        let Some(&esc) = bytes.get(i + 1) else {
            out.push(b'\\');
            break;
        };
        i += decode_go_escape_seq(bytes, i, esc, &mut out);
    }
    String::from_utf8(out).unwrap_or_else(|_| inner.to_owned())
}

fn decode_go_escape_seq(bytes: &[u8], i: usize, esc: u8, out: &mut Vec<u8>) -> usize {
    let simple = match esc {
        b'a' => Some(0x07),
        b'b' => Some(0x08),
        b'f' => Some(0x0C),
        b'n' => Some(b'\n'),
        b'r' => Some(b'\r'),
        b't' => Some(b'\t'),
        b'v' => Some(0x0B),
        b'\\' => Some(b'\\'),
        b'"' => Some(b'"'),
        _ => None,
    };
    if let Some(byte) = simple {
        out.push(byte);
        return 2;
    }
    match esc {
        b'x' => {
            if let Some(byte) = parse_go_hex_byte(bytes.get(i + 2..i + 4)) {
                out.push(byte);
                return 4;
            }
        }
        b'0'..=b'7' => {
            if let Some(byte) = parse_go_octal_byte(bytes.get(i + 1..i + 4)) {
                out.push(byte);
                return 4;
            }
        }
        b'u' => {
            if let Some(ch) = parse_go_unicode_escape(bytes.get(i + 2..i + 6)) {
                push_utf8_char(ch, out);
                return 6;
            }
        }
        b'U' => {
            if let Some(ch) = parse_go_unicode_escape(bytes.get(i + 2..i + 10)) {
                push_utf8_char(ch, out);
                return 10;
            }
        }
        _ => {}
    }
    out.push(b'\\');
    out.push(esc);
    2
}

fn push_utf8_char(ch: char, out: &mut Vec<u8>) {
    let mut buf = [0u8; 4];
    out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
}

fn hex_digit_val(b: u8) -> Option<u32> {
    match b {
        b'0'..=b'9' => Some(u32::from(b - b'0')),
        b'a'..=b'f' => Some(u32::from(b - b'a' + 10)),
        b'A'..=b'F' => Some(u32::from(b - b'A' + 10)),
        _ => None,
    }
}

fn parse_go_hex_byte(slice: Option<&[u8]>) -> Option<u8> {
    let [hi, lo] = *slice? else {
        return None;
    };
    let val = (hex_digit_val(hi)? << 4) | hex_digit_val(lo)?;
    u8::try_from(val).ok()
}

fn parse_go_octal_byte(slice: Option<&[u8]>) -> Option<u8> {
    let [d0, d1, d2] = *slice? else {
        return None;
    };
    if !((b'0'..=b'7').contains(&d0) && (b'0'..=b'7').contains(&d1) && (b'0'..=b'7').contains(&d2))
    {
        return None;
    }
    let val = u16::from(d0 - b'0') * 64 + u16::from(d1 - b'0') * 8 + u16::from(d2 - b'0');
    u8::try_from(val).ok()
}

fn parse_go_unicode_escape(slice: Option<&[u8]>) -> Option<char> {
    let bytes = slice?;
    let mut val = 0u32;
    for &b in bytes {
        val = (val << 4) | hex_digit_val(b)?;
    }
    char::from_u32(val)
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/languages/go_strings.rs"]
mod tests;
