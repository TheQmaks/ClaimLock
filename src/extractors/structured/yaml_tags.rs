const MAX_YAML_TAG_DIRECTIVES: usize = 128;
pub(super) const MAX_YAML_EXPANDED_TAG_BYTES: usize = 4 * 1024 * 1024;
const MERGE_TAG_URI: &[u8] = b"tag:yaml.org,2002:merge";

#[derive(Debug, Clone, Copy, Default)]
pub(super) struct YamlPrescanFlags {
    pub(super) has_plain_merge_key: bool,
    pub(super) has_non_plain_merge_key: bool,
}

impl YamlPrescanFlags {
    pub(super) const fn record_merge_key(&mut self, is_plain: bool, tag: YamlScalarTag) {
        match (is_plain, tag) {
            (true, YamlScalarTag::None | YamlScalarTag::Merge) | (false, YamlScalarTag::Merge) => {
                self.has_plain_merge_key = true;
            }
            // `!` and valid local `!foo` tags deserialize as `Value::Tagged`, never colliding with `Value::String("<<")`.
            (_, YamlScalarTag::NonSpecific | YamlScalarTag::Other) => {}
            _ => self.has_non_plain_merge_key = true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum YamlScalarTag {
    None,
    NonSpecific,
    Merge,
    ExemptNonMerge,
    Other,
    /// Conservative tag classification that is neither overwide-int exempt nor merge-collision exempt.
    Unknown,
}

impl YamlScalarTag {
    pub(super) const fn is_overwide_int_exempt(self) -> bool {
        matches!(self, Self::Merge | Self::ExemptNonMerge)
    }
}

pub(super) const fn utf8_char_width(first: u8) -> usize {
    match first {
        0xC0..=0xDF => 2,
        0xE0..=0xEF => 3,
        0xF0..=0xF7 => 4,
        _ => 1,
    }
}

/// Returns the byte length of a YAML line break at `bytes[i]` (matching libyaml `IS_BREAK_AT!`:
/// `\n`, `\r\n`, `\r`, U+0085 NEL, U+2028 LS, U+2029 PS), or `0` if not a line break.
pub(super) fn yaml_break_len(bytes: &[u8], i: usize) -> usize {
    match bytes.get(i) {
        Some(b'\n') => 1,
        Some(b'\r') => 1 + usize::from(bytes.get(i + 1) == Some(&b'\n')),
        Some(0xC2) if bytes.get(i + 1) == Some(&0x85) => 2,
        Some(0xE2)
            if bytes.get(i + 1) == Some(&0x80) && matches!(bytes.get(i + 2), Some(0xA8 | 0xA9)) =>
        {
            3
        }
        _ => 0,
    }
}

pub(super) fn is_blank(bytes: &[u8], i: usize) -> bool {
    matches!(bytes.get(i), Some(b' ' | b'\t'))
}

pub(super) fn is_breakz(bytes: &[u8], i: usize) -> bool {
    i >= bytes.len() || yaml_break_len(bytes, i) > 0
}

pub(super) fn is_blankz(bytes: &[u8], i: usize) -> bool {
    is_blank(bytes, i) || is_breakz(bytes, i)
}

pub(super) const fn is_yaml_alpha(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-')
}

pub(super) fn is_tag_uri_byte(byte: u8, verbatim: bool) -> bool {
    is_yaml_alpha(byte)
        || b";/?:@&=+$.%!~*'()".contains(&byte)
        || (verbatim && matches!(byte, b',' | b'[' | b']'))
}

pub(super) fn at_doc_indicator(bytes: &[u8], i: usize) -> bool {
    (bytes[i..].starts_with(b"---") || bytes[i..].starts_with(b"...")) && is_blankz(bytes, i + 3)
}

/// Parses a YAML block-scalar header starting immediately after `|` or `>`.
/// Returns `(new_pos, new_line, new_col, indent_increment, strip_chomp)`.
fn parse_block_scalar_header_bytes(
    bytes: &[u8],
    mut pos: usize,
    mut line: usize,
    mut col: usize,
) -> Option<(usize, usize, usize, usize, bool)> {
    let mut chomp: Option<u8> = None;
    let mut increment: Option<usize> = None;
    while pos < bytes.len() {
        match bytes[pos] {
            b @ (b'+' | b'-') if chomp.is_none() => {
                chomp = Some(b);
                pos += 1;
                col += 1;
            }
            b'0' if increment.is_none() => return None,
            b'1'..=b'9' if increment.is_none() => {
                increment = Some(usize::from(bytes[pos] - b'0'));
                pos += 1;
                col += 1;
            }
            _ => break,
        }
    }
    while is_blank(bytes, pos) {
        pos += 1;
        col += 1;
    }
    if bytes.get(pos) == Some(&b'#') {
        while !is_breakz(bytes, pos) {
            pos = (pos + utf8_char_width(bytes[pos])).min(bytes.len());
            col += 1;
        }
    }
    if !is_breakz(bytes, pos) {
        return None;
    }
    let bl = yaml_break_len(bytes, pos);
    if bl > 0 {
        pos += bl;
        line += 1;
        col = 0;
    }
    Some((pos, line, col, increment.unwrap_or(0), chomp == Some(b'-')))
}

/// Scans leading spaces and blank lines inside a YAML block scalar, updating `block_indent`
/// and returning `(pos, line, col, break_count)` or `None` on forbidden tab indentation.
fn scan_block_scalar_breaks_bytes(
    bytes: &[u8],
    mut pos: usize,
    mut line: usize,
    mut col: usize,
    indent: isize,
    block_indent: &mut usize,
) -> Option<(usize, usize, usize, usize)> {
    let mut max_indent = 0usize;
    let mut breaks = 0usize;
    loop {
        while (*block_indent == 0 || col < *block_indent) && bytes.get(pos) == Some(&b' ') {
            pos += 1;
            col += 1;
        }
        if col > max_indent {
            max_indent = col;
        }
        if (*block_indent == 0 || col < *block_indent) && bytes.get(pos) == Some(&b'\t') {
            return None;
        }
        let bl = yaml_break_len(bytes, pos);
        if bl == 0 {
            break;
        }
        breaks += 1;
        pos += bl;
        line += 1;
        col = 0;
    }
    if *block_indent == 0 {
        let min_indent = usize::try_from((indent + 1).max(1)).unwrap_or(1);
        *block_indent = max_indent.max(min_indent);
    }
    Some((pos, line, col, breaks))
}

/// Scans whitespace and line breaks between plain-scalar segments, returning updated
/// `(pos, line, col)` or `None` on invalid leading-tab indentation.
pub(super) fn scan_plain_whitespace_bytes(
    bytes: &[u8],
    mut pos: usize,
    mut line: usize,
    mut col: usize,
    min_indent: isize,
    leading_blanks: &mut bool,
) -> Option<(usize, usize, usize)> {
    loop {
        if is_blank(bytes, pos) {
            if *leading_blanks
                && isize::try_from(col).unwrap_or(isize::MAX) < min_indent
                && bytes[pos] == b'\t'
            {
                return None;
            }
            pos += 1;
            col += 1;
        } else {
            let bl = yaml_break_len(bytes, pos);
            if bl == 0 {
                return Some((pos, line, col));
            }
            pos += bl;
            line += 1;
            col = 0;
            *leading_blanks = true;
        }
    }
}

/// Returns `true` when the raw interior bytes of a YAML double-quoted scalar decode to `"<<"`.
pub(super) fn double_quoted_decodes_to_merge(raw: &[u8]) -> bool {
    if raw == b"<<" {
        return true;
    }
    if !raw.contains(&b'\\') {
        return false;
    }
    let mut i = 0usize;
    let mut matched = 0usize;
    while i < raw.len() {
        if raw[i] == b'\\' {
            i += 1;
            let bl = yaml_break_len(raw, i);
            if bl > 0 {
                i += bl;
                while matches!(raw.get(i), Some(b' ' | b'\t')) {
                    i += 1;
                }
                continue;
            }
            let hex_len = match raw.get(i) {
                Some(b'x') => 2,
                Some(b'u') => 4,
                Some(b'U') => 8,
                _ => return false,
            };
            let hex = raw.get(i + 1..i + 1 + hex_len);
            if matched >= 2
                || hex
                    .and_then(|h| std::str::from_utf8(h).ok())
                    .and_then(|s| u32::from_str_radix(s, 16).ok())
                    .is_none_or(|cp| cp != u32::from(b'<'))
            {
                return false;
            }
            matched += 1;
            i += 1 + hex_len;
        } else if raw[i] == b'<' {
            if matched >= 2 {
                return false;
            }
            matched += 1;
            i += 1;
        } else {
            return false;
        }
    }
    matched == 2
}

/// Zero-allocation streaming percent decoder + RFC 3629 UTF-8 validator for arbitrarily long
/// YAML tags (bounded globally by `MAX_YAML_EXPANDED_TAG_BYTES`), retaining only the 24-byte
/// prefix needed to classify `tag:yaml.org,2002:merge` vs `!` local tags vs external URIs.
struct StreamingTagDecoder {
    prefix: [u8; 24],
    total_len: usize,
    utf8_buf: [u8; 4],
    utf8_len: usize,
    utf8_need: usize,
}

impl StreamingTagDecoder {
    const fn new() -> Self {
        Self {
            prefix: [0; 24],
            total_len: 0,
            utf8_buf: [0; 4],
            utf8_len: 0,
            utf8_need: 0,
        }
    }

    fn push_byte(&mut self, byte: u8) -> Result<(), &'static str> {
        if byte == 0 {
            return Err("YAML tag contains NUL byte");
        }
        if self.total_len < self.prefix.len() {
            self.prefix[self.total_len] = byte;
        }
        self.total_len = self.total_len.saturating_add(1);
        if self.utf8_need == 0 {
            if byte < 0x80 {
                return Ok(());
            }
            let width = match byte {
                0xC2..=0xDF => 2,
                0xE0..=0xEF => 3,
                0xF0..=0xF4 => 4,
                _ => return Err("YAML tag contains invalid UTF-8"),
            };
            self.utf8_buf[0] = byte;
            self.utf8_len = 1;
            self.utf8_need = width;
            return Ok(());
        }
        self.utf8_buf[self.utf8_len] = byte;
        self.utf8_len += 1;
        if self.utf8_len == self.utf8_need {
            if std::str::from_utf8(&self.utf8_buf[..self.utf8_need]).is_err() {
                return Err("YAML tag contains invalid UTF-8");
            }
            self.utf8_len = 0;
            self.utf8_need = 0;
        }
        Ok(())
    }

    fn feed_percent_encoded(&mut self, part: &[u8]) -> Result<bool, &'static str> {
        let mut i = 0usize;
        while i < part.len() {
            if part[i] == b'%' {
                let (Some(&h), Some(&l)) = (part.get(i + 1), part.get(i + 2)) else {
                    return Ok(false);
                };
                let (Some(hi), Some(lo)) = (decode_hex_nibble(h), decode_hex_nibble(l)) else {
                    return Ok(false);
                };
                self.push_byte((hi << 4) | lo)?;
                i += 3;
            } else {
                self.push_byte(part[i])?;
                i += 1;
            }
        }
        Ok(true)
    }

    fn finish(self) -> Result<YamlScalarTag, &'static str> {
        if self.utf8_need != 0 {
            return Err("YAML tag contains invalid UTF-8");
        }
        if self.total_len == MERGE_TAG_URI.len()
            && &self.prefix[..MERGE_TAG_URI.len()] == MERGE_TAG_URI
        {
            Ok(YamlScalarTag::Merge)
        } else if self.total_len > 0 && self.prefix[0] != b'!' {
            Ok(YamlScalarTag::ExemptNonMerge)
        } else {
            Ok(YamlScalarTag::Other)
        }
    }
}

#[derive(Default)]
pub(super) struct YamlTagDirectives<'a> {
    entries: Vec<(&'a [u8], &'a [u8], bool)>,
    overflowed: bool,
}

impl<'a> YamlTagDirectives<'a> {
    pub(super) const fn new() -> Self {
        Self {
            entries: Vec::new(),
            overflowed: false,
        }
    }

    pub(super) fn clear(&mut self) {
        self.entries.clear();
        self.overflowed = false;
    }

    pub(super) fn parse_directive(&mut self, line: &'a [u8]) -> Result<(), &'static str> {
        let Some(mut rest) = line.strip_prefix(b"%TAG") else {
            return Ok(());
        };
        if !matches!(rest.first(), Some(b' ' | b'\t')) {
            return Ok(());
        }
        while matches!(rest.first(), Some(b' ' | b'\t')) {
            rest = &rest[1..];
        }
        let h_end = rest
            .iter()
            .position(|&b| matches!(b, b' ' | b'\t' | b'#'))
            .unwrap_or(rest.len());
        let handle = &rest[..h_end];
        if !handle.starts_with(b"!") {
            return Ok(());
        }
        rest = &rest[h_end..];
        if !matches!(rest.first(), Some(b' ' | b'\t')) {
            return Ok(());
        }
        while matches!(rest.first(), Some(b' ' | b'\t')) {
            rest = &rest[1..];
        }
        let p_end = rest
            .iter()
            .position(|&b| matches!(b, b' ' | b'\t' | b'#'))
            .unwrap_or(rest.len());
        let prefix = &rest[..p_end];
        if prefix.is_empty() {
            return Ok(());
        }
        let has_pct = prefix.contains(&b'%');
        if has_pct {
            let mut dec = StreamingTagDecoder::new();
            match dec.feed_percent_encoded(prefix) {
                Err("YAML tag contains NUL byte") => {
                    return Err("YAML %TAG directive contains NUL byte");
                }
                Err(_) => return Err("YAML %TAG directive contains invalid UTF-8"),
                Ok(true) => {
                    if dec.finish().is_err() {
                        return Err("YAML %TAG directive contains invalid UTF-8");
                    }
                }
                Ok(false) => {}
            }
        }
        if let Some(slot) = self.entries.iter_mut().find(|(h, _, _)| *h == handle) {
            slot.1 = prefix;
            slot.2 = has_pct;
            Ok(())
        } else if self.entries.len() < MAX_YAML_TAG_DIRECTIVES {
            self.entries.push((handle, prefix, has_pct));
            Ok(())
        } else {
            self.overflowed = true;
            Err("YAML %TAG directive count exceeds limit")
        }
    }

    /// Classifies a YAML tag and returns `(tag, expanded_byte_len)` while rejecting `%00` NUL
    /// octets and invalid UTF-8 percent escapes that diverge between `unsafe-libyaml` and `serde_yaml_ng`.
    pub(super) fn classify_tag_checked(
        &self,
        raw_tag: &[u8],
    ) -> Result<(YamlScalarTag, usize), &'static str> {
        if self.overflowed {
            return Ok((YamlScalarTag::Unknown, raw_tag.len()));
        }
        if raw_tag == b"!" {
            return Ok((YamlScalarTag::NonSpecific, 1));
        }
        if let Some(uri) = raw_tag
            .strip_prefix(b"!<")
            .and_then(|s| s.strip_suffix(b">"))
        {
            return classify_verbatim_tag(uri);
        }
        if !raw_tag.starts_with(b"!") {
            return Ok((YamlScalarTag::None, 0));
        }
        // Mirror libyaml `yaml_parser_scan_tag_handle`: named handles contain only `is_yaml_alpha`.
        let alpha_len = raw_tag[1..]
            .iter()
            .take_while(|&&b| is_yaml_alpha(b))
            .count();
        let (handle, suffix) = if raw_tag.get(1 + alpha_len) == Some(&b'!') {
            (&raw_tag[..alpha_len + 2], &raw_tag[alpha_len + 2..])
        } else {
            (&raw_tag[..1], &raw_tag[1..])
        };
        let (prefix, prefix_has_pct) = self
            .entries
            .iter()
            .find(|(h, _, _)| *h == handle)
            .map_or_else(
                || {
                    if handle == b"!!" {
                        (b"tag:yaml.org,2002:".as_slice(), false)
                    } else {
                        (b"!".as_slice(), false)
                    }
                },
                |(_, p, has_pct)| (*p, *has_pct),
            );
        let expanded_len = prefix.len().saturating_add(suffix.len());
        if prefix_has_pct || suffix.contains(&b'%') {
            return classify_percent_encoded_parts(prefix, suffix, expanded_len);
        }
        let tag = if expanded_len == MERGE_TAG_URI.len()
            && MERGE_TAG_URI.starts_with(prefix)
            && &MERGE_TAG_URI[prefix.len()..] == suffix
        {
            YamlScalarTag::Merge
        } else if !prefix.is_empty() && !prefix.starts_with(b"!") {
            YamlScalarTag::ExemptNonMerge
        } else {
            YamlScalarTag::Other
        };
        Ok((tag, expanded_len))
    }

    #[cfg(test)]
    pub(super) fn classify_tag(&self, raw_tag: &[u8]) -> YamlScalarTag {
        self.classify_tag_checked(raw_tag)
            .map_or(YamlScalarTag::Unknown, |(tag, _)| tag)
    }
}

fn classify_percent_encoded_parts(
    prefix: &[u8],
    suffix: &[u8],
    expanded_len: usize,
) -> Result<(YamlScalarTag, usize), &'static str> {
    let mut dec = StreamingTagDecoder::new();
    if !dec.feed_percent_encoded(prefix)? || !dec.feed_percent_encoded(suffix)? {
        return Ok((YamlScalarTag::Unknown, expanded_len));
    }
    Ok((dec.finish()?, expanded_len))
}

fn classify_verbatim_tag(uri: &[u8]) -> Result<(YamlScalarTag, usize), &'static str> {
    let expanded_len = uri.len();
    if uri.contains(&b'%') {
        return classify_percent_encoded_parts(uri, b"", expanded_len);
    }
    Ok((classify_decoded_uri(uri)?, expanded_len))
}

const fn decode_hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn classify_decoded_uri(uri: &[u8]) -> Result<YamlScalarTag, &'static str> {
    if std::str::from_utf8(uri).is_err() {
        return Err("YAML tag contains invalid UTF-8");
    }
    if uri == MERGE_TAG_URI {
        Ok(YamlScalarTag::Merge)
    } else if !uri.is_empty() && !uri.starts_with(b"!") {
        Ok(YamlScalarTag::ExemptNonMerge)
    } else {
        Ok(YamlScalarTag::Other)
    }
}

/// Matches the exact untagged plain-scalar integer inputs that `serde_yaml_ng` overflows out of
/// `u128`/`i128` and silently rounds to a finite `f64` (excluding hex/oct/bin, leading-zero
/// `digits_but_not_number` strings, and `> f64::MAX` scalars which `serde_yaml_ng` keeps as strings).
pub(super) fn is_overwide_yaml_int_scalar(raw: &str) -> bool {
    let (neg, body) = match raw.as_bytes().first() {
        Some(b'-') => (true, &raw[1..]),
        Some(b'+') => (false, &raw[1..]),
        _ => (false, raw),
    };
    if body.is_empty() || !body.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    if body.len() > 1 && body.starts_with('0') {
        return false;
    }
    let overflows_128 = if neg {
        raw.parse::<i128>().is_err()
    } else {
        body.parse::<u128>().is_err()
    };
    if !overflows_128 {
        return false;
    }
    let float_str = raw.strip_prefix('+').unwrap_or(raw);
    float_str.parse::<f64>().is_ok_and(f64::is_finite)
}

pub(super) fn followed_by_colon_bytes(
    bytes: &[u8],
    after_pos: usize,
    allow_adjacent_colon: bool,
) -> bool {
    let mut probe = after_pos;
    while is_blank(bytes, probe) {
        probe += 1;
    }
    bytes.get(probe) == Some(&b':') && (allow_adjacent_colon || is_blankz(bytes, probe + 1))
}

pub(super) fn effective_yaml_scalar_tag(
    flow_level: usize,
    scalar_line: usize,
    pending_tag: Option<(usize, YamlScalarTag)>,
    is_map_key: bool,
) -> YamlScalarTag {
    pending_tag
        .filter(|&(tl, _)| !(flow_level == 0 && tl < scalar_line && is_map_key))
        .map_or(YamlScalarTag::None, |(_, t)| t)
}

pub(super) fn check_overwide_yaml_int(
    check_overwide_ints: bool,
    raw: &[u8],
    tag: YamlScalarTag,
    target_label: &str,
) -> Result<(), crate::errors::ClaimLockError> {
    if check_overwide_ints
        && !tag.is_overwide_int_exempt()
        && std::str::from_utf8(raw).is_ok_and(is_overwide_yaml_int_scalar)
    {
        return Err(crate::errors::ClaimLockError::broken_target(
            target_label,
            "YAML integer exceeds 128-bit precision limit",
        ));
    }
    Ok(())
}

pub(super) fn scan_yaml_tag_end(
    bytes: &[u8],
    mut pos: usize,
    mut col: usize,
) -> Option<(usize, usize)> {
    let skip = |bytes: &[u8], pos: &mut usize, col: &mut usize, verbatim: bool| {
        while bytes
            .get(*pos)
            .is_some_and(|&b| is_tag_uri_byte(b, verbatim))
        {
            (*pos, *col) = (*pos + 1, *col + 1);
        }
    };
    if bytes[pos..].starts_with(b"!<") {
        (pos, col) = (pos + 2, col + 2);
        let uri_start = pos;
        skip(bytes, &mut pos, &mut col, true);
        if pos == uri_start || bytes.get(pos) != Some(&b'>') {
            return None;
        }
        (pos, col) = (pos + 1, col + 1);
    } else {
        (pos, col) = (pos + 1, col + 1);
        while bytes.get(pos).is_some_and(|&b| is_yaml_alpha(b)) {
            (pos, col) = (pos + 1, col + 1);
        }
        if bytes.get(pos) == Some(&b'!') {
            (pos, col) = (pos + 1, col + 1);
        }
        skip(bytes, &mut pos, &mut col, false);
    }
    Some((pos, col))
}

/// Scans a YAML block scalar starting immediately after `|` or `>`, returning
/// `(new_pos, new_line, new_col, is_merge_scalar)` or `None` on invalid header/indentation.
pub(super) fn scan_block_scalar_bytes(
    bytes: &[u8],
    pos: usize,
    line: usize,
    col: usize,
    indent: isize,
) -> Option<(usize, usize, usize, bool)> {
    let (mut pos, mut line, mut col, increment, strip_chomp) =
        parse_block_scalar_header_bytes(bytes, pos, line, col)?;
    let mut block_indent = if increment > 0 {
        usize::try_from(indent.max(0)).unwrap_or(0) + increment
    } else {
        0
    };
    let (next_pos, next_line, next_col, lead_breaks) =
        scan_block_scalar_breaks_bytes(bytes, pos, line, col, indent, &mut block_indent)?;
    (pos, line, col) = (next_pos, next_line, next_col);
    let (mut content_lines, mut single_merge, mut had_break) = (0usize, false, false);
    while pos < bytes.len() && col == block_indent {
        let line_start = pos;
        while !is_breakz(bytes, pos) {
            pos = (pos + utf8_char_width(bytes[pos])).min(bytes.len());
            col += 1;
        }
        content_lines += 1;
        single_merge = content_lines == 1 && lead_breaks == 0 && &bytes[line_start..pos] == b"<<";
        had_break = pos < bytes.len();
        let bl = yaml_break_len(bytes, pos);
        if bl > 0 {
            (pos, line, col) = (pos + bl, line + 1, 0);
        }
        let (np, nl, nc, trail_breaks) =
            scan_block_scalar_breaks_bytes(bytes, pos, line, col, indent, &mut block_indent)?;
        (pos, line, col) = (np, nl, nc);
        had_break |= trail_breaks > 0;
    }
    Some((pos, line, col, single_merge && (strip_chomp || !had_break)))
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/structured/yaml_tags.rs"]
mod tests;
