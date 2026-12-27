use crate::errors::ClaimLockError;

use super::MAX_STRUCTURED_DEPTH;
use super::prescan::{MAX_PRESCAN_TOKENS, depth_limit_error, node_limit_error};
use super::yaml::{YamlMergeAnchors, YamlScalarMeta, YamlScalarRole};
use super::yaml_tags::{
    MAX_YAML_EXPANDED_TAG_BYTES, YamlPrescanFlags, YamlScalarTag, YamlTagDirectives,
    at_doc_indicator, check_overwide_yaml_int, double_quoted_decodes_to_merge,
    effective_yaml_scalar_tag, followed_by_colon_bytes, is_blank, is_blankz, is_breakz,
    is_yaml_alpha, scan_block_scalar_bytes, scan_plain_whitespace_bytes, scan_yaml_tag_end,
    utf8_char_width, yaml_break_len as break_len,
};

#[derive(Clone, Copy)]
struct ScalarStart<'a> {
    line: usize,
    tag: Option<(usize, YamlScalarTag)>,
    anchor: Option<(&'a [u8], usize)>,
}

#[derive(Clone, Copy)]
struct SimpleKey {
    line: usize,
    col: usize,
    index: usize,
    required: bool,
}

/// Zero-allocation scanner mirroring `unsafe-libyaml`'s `yaml_parser_fetch_next_token` state
/// machine to enforce nesting depth, token bounds, merge-key fidelity, and >128-bit int rejection.
struct YamlScanner<'a> {
    bytes: &'a [u8],
    target_label: &'a str,
    pos: usize,
    line: usize,
    col: usize,
    flow_level: usize,
    flow_is_map: [bool; MAX_STRUCTURED_DEPTH + 1],
    flow_after_colon: [bool; MAX_STRUCTURED_DEPTH + 1],
    indent: isize,
    indents: [isize; MAX_STRUCTURED_DEPTH],
    indents_len: usize,
    simple_key_allowed: bool,
    simple_keys: [Option<SimpleKey>; MAX_STRUCTURED_DEPTH + 1],
    tokens: usize,
    expanded_tag_bytes: usize,
    check_overwide_ints: bool,
    pending_tag: Option<(usize, YamlScalarTag)>,
    pending_explicit_key: bool,
    merge_anchors: YamlMergeAnchors<'a>,
    tag_directives: YamlTagDirectives<'a>,
    flags: YamlPrescanFlags,
}

impl<'a> YamlScanner<'a> {
    fn new(bytes: &'a [u8], target_label: &'a str, check_overwide_ints: bool) -> Self {
        Self {
            bytes,
            target_label,
            pos: 0,
            line: 0,
            col: 0,
            flow_level: 0,
            flow_is_map: [false; MAX_STRUCTURED_DEPTH + 1],
            flow_after_colon: [false; MAX_STRUCTURED_DEPTH + 1],
            indent: -1,
            indents: [-1; MAX_STRUCTURED_DEPTH],
            indents_len: 0,
            simple_key_allowed: true,
            simple_keys: [None; MAX_STRUCTURED_DEPTH + 1],
            tokens: 0,
            expanded_tag_bytes: 0,
            check_overwide_ints,
            pending_tag: None,
            pending_explicit_key: false,
            merge_anchors: YamlMergeAnchors::default(),
            tag_directives: YamlTagDirectives::new(),
            flags: YamlPrescanFlags::default(),
        }
    }

    const fn advance_ascii(&mut self, n: usize) {
        (self.pos, self.col) = (self.pos + n, self.col + n);
    }

    fn advance_char(&mut self) {
        self.pos = (self.pos + utf8_char_width(self.bytes[self.pos])).min(self.bytes.len());
        self.col += 1;
    }

    const fn consume_break(&mut self, len: usize) {
        (self.pos, self.line, self.col) = (self.pos + len, self.line + 1, 0);
    }

    fn advance_line_or_char(&mut self) {
        let bl = break_len(self.bytes, self.pos);
        if bl > 0 {
            self.consume_break(bl);
        } else {
            self.advance_char();
        }
    }

    fn bump_tokens(&mut self) -> Result<(), ClaimLockError> {
        self.tokens += 1;
        (self.tokens <= MAX_PRESCAN_TOKENS)
            .then_some(())
            .ok_or_else(|| node_limit_error(self.target_label))
    }

    fn check_depth(&self, next_depth: usize) -> Result<(), ClaimLockError> {
        (next_depth <= MAX_STRUCTURED_DEPTH)
            .then_some(())
            .ok_or_else(|| depth_limit_error(self.target_label, "YAML"))
    }

    fn roll_indent(&mut self, col: usize) -> Result<(), ClaimLockError> {
        if self.flow_level == 0 {
            let col_i = isize::try_from(col).unwrap_or(isize::MAX);
            if self.indent < col_i {
                self.check_depth(self.indents_len + 1)?;
                self.indents[self.indents_len] = self.indent;
                self.indents_len += 1;
                self.indent = col_i;
            }
        }
        Ok(())
    }

    const fn unroll_indent(&mut self, col: isize) {
        while self.flow_level == 0 && self.indent > col && self.indents_len > 0 {
            self.indents_len -= 1;
            self.indent = self.indents[self.indents_len];
        }
    }

    fn stale_simple_keys(&mut self) -> bool {
        for slot in &mut self.simple_keys[..=self.flow_level] {
            if let Some(sk) = *slot
                && (sk.line < self.line || sk.index.saturating_add(1024) < self.pos)
            {
                if sk.required {
                    return false;
                }
                *slot = None;
            }
        }
        true
    }

    const fn remove_simple_key(&mut self) -> bool {
        if let Some(sk) = self.simple_keys[self.flow_level]
            && sk.required
        {
            return false;
        }
        self.simple_keys[self.flow_level] = None;
        true
    }

    fn save_simple_key(&mut self) -> bool {
        let required =
            self.flow_level == 0 && self.indent == isize::try_from(self.col).unwrap_or(isize::MAX);
        if self.simple_key_allowed {
            if !self.remove_simple_key() {
                return false;
            }
            self.simple_keys[self.flow_level] = Some(SimpleKey {
                line: self.line,
                col: self.col,
                index: self.pos,
                required,
            });
        }
        true
    }

    fn scan_to_next_token(&mut self) {
        loop {
            // `serde_yaml_ng` pre-sets `YAML_UTF8_ENCODING`, bypassing `yaml_parser_determine_encoding`,
            // so libyaml skips even a stream-initial UTF-8 BOM here and advances `mark.column` to 1.
            if self.col == 0 && self.bytes[self.pos..].starts_with(b"\xEF\xBB\xBF") {
                self.pos += 3;
                self.col += 1;
            }
            while self.bytes.get(self.pos) == Some(&b' ')
                || ((self.flow_level > 0 || !self.simple_key_allowed)
                    && self.bytes.get(self.pos) == Some(&b'\t'))
            {
                (self.pos, self.col) = (self.pos + 1, self.col + 1);
            }
            if self.bytes.get(self.pos) == Some(&b'#') {
                while !is_breakz(self.bytes, self.pos) {
                    self.advance_char();
                }
            }
            if self.bytes.get(self.pos) == Some(&b'\n') {
                (self.pos, self.line, self.col) = (self.pos + 1, self.line + 1, 0);
            } else {
                let bl = break_len(self.bytes, self.pos);
                if bl == 0 {
                    break;
                }
                self.consume_break(bl);
            }
            if self.flow_level == 0 {
                self.simple_key_allowed = true;
            }
        }
    }

    fn fetch_next_token(&mut self) -> Result<bool, ClaimLockError> {
        self.scan_to_next_token();
        if !self.stale_simple_keys() {
            return Ok(false);
        }
        let col_i = isize::try_from(self.col).unwrap_or(isize::MAX);
        if self.flow_level == 0 {
            if self
                .pending_tag
                .is_some_and(|(tag_line, _)| self.line > tag_line && col_i <= self.indent)
            {
                self.pending_tag = None;
            }
            if let Some((_, anc_line)) = self.merge_anchors.pending
                && self.line > anc_line
                && col_i <= self.indent
            {
                self.merge_anchors.drop_pending_binding();
            }
        }
        self.unroll_indent(col_i);
        if self.pos >= self.bytes.len() {
            if self.merge_anchors.pending.is_some() {
                self.merge_anchors.drop_pending_binding();
            }
            return Ok(false);
        }
        let b = self.bytes[self.pos];
        if self.col == 0 && b == b'%' {
            (self.pending_tag, self.pending_explicit_key) = (None, false);
            if self.merge_anchors.pending.is_some() {
                self.merge_anchors.drop_pending_binding();
            }
            return self.fetch_directive();
        }
        if self.col == 0 && at_doc_indicator(self.bytes, self.pos) {
            if self.bytes[self.pos..].starts_with(b"...") {
                self.tag_directives.clear();
            }
            (self.pending_tag, self.pending_explicit_key) = (None, false);
            self.merge_anchors.clear_all();
            self.unroll_indent(-1);
            if !self.remove_simple_key() {
                return Ok(false);
            }
            self.simple_key_allowed = false;
            self.advance_ascii(3);
            self.bump_tokens()?;
            return Ok(true);
        }
        self.dispatch_token(b)
    }

    fn dispatch_token(&mut self, b: u8) -> Result<bool, ClaimLockError> {
        let keep_tag = matches!(b, b'!' | b'&' | b'*');
        let keep_key = matches!(b, b'!' | b'&')
            || (b == b'?' && (self.flow_level != 0 || is_blankz(self.bytes, self.pos + 1)));
        let keep_anchor = matches!(b, b'!' | b'&');
        let res = match b {
            b'[' | b'{' => self.fetch_flow_open(b == b'{'),
            b']' | b'}' => Ok(self.fetch_flow_close()),
            b',' => self.fetch_flow_entry(),
            b'-' if is_blankz(self.bytes, self.pos + 1) => self.fetch_block_indicator(true),
            b'?' if self.flow_level != 0 || is_blankz(self.bytes, self.pos + 1) => {
                self.pending_explicit_key = true;
                self.fetch_block_indicator(false)
            }
            b':' if self.flow_level != 0 || is_blankz(self.bytes, self.pos + 1) => {
                self.fetch_value()
            }
            b'*' | b'&' => self.fetch_anchor(b == b'&'),
            b'!' => self.fetch_tag(),
            b'|' | b'>' if self.flow_level == 0 => self.fetch_block_scalar(),
            b'\'' => self.fetch_flow_scalar(true),
            b'"' => self.fetch_flow_scalar(false),
            b'%' | b'@' | b'`' | b'#' | b'|' | b'>' | b'\t' | b' ' => Ok(false),
            _ => self.fetch_plain_scalar(),
        };
        if !keep_tag {
            self.pending_tag = None;
        }
        if !keep_key {
            self.pending_explicit_key = false;
        }
        if !keep_anchor && self.merge_anchors.pending.is_some() {
            self.merge_anchors.drop_pending_binding();
        }
        res
    }

    fn consume_opt_break(&mut self) {
        let bl = break_len(self.bytes, self.pos);
        if bl > 0 {
            self.consume_break(bl);
        }
    }

    fn fetch_directive(&mut self) -> Result<bool, ClaimLockError> {
        self.unroll_indent(-1);
        if !self.remove_simple_key() {
            return Ok(false);
        }
        self.simple_key_allowed = false;
        self.bump_tokens()?;
        let start = self.pos;
        while !is_breakz(self.bytes, self.pos) {
            self.advance_char();
        }
        self.tag_directives
            .parse_directive(&self.bytes[start..self.pos])
            .map_err(|msg| ClaimLockError::broken_target(self.target_label, msg))?;
        self.consume_opt_break();
        Ok(true)
    }

    fn fetch_flow_open(&mut self, is_map: bool) -> Result<bool, ClaimLockError> {
        if !self.save_simple_key() {
            return Ok(false);
        }
        self.merge_anchors.drop_pending_binding();
        self.check_depth(self.indents_len + self.flow_level + 1)?;
        self.flow_level += 1;
        self.flow_is_map[self.flow_level] = is_map;
        self.flow_after_colon[self.flow_level] = false;
        self.simple_keys[self.flow_level] = None;
        self.simple_key_allowed = true;
        self.advance_ascii(1);
        self.bump_tokens()?;
        Ok(true)
    }

    const fn fetch_flow_close(&mut self) -> bool {
        if !self.remove_simple_key() || self.flow_level == 0 {
            return false;
        }
        self.flow_level -= 1;
        self.simple_key_allowed = false;
        self.pos += 1;
        self.col += 1;
        true
    }

    fn fetch_flow_entry(&mut self) -> Result<bool, ClaimLockError> {
        if !self.remove_simple_key() {
            return Ok(false);
        }
        self.flow_after_colon[self.flow_level] = false;
        self.simple_key_allowed = true;
        self.advance_ascii(1);
        self.bump_tokens()?;
        Ok(true)
    }

    fn fetch_block_indicator(
        &mut self,
        allow_simple_key_in_flow: bool,
    ) -> Result<bool, ClaimLockError> {
        if self.flow_level == 0 {
            if !self.simple_key_allowed {
                return Ok(false);
            }
            self.roll_indent(self.col)?;
        }
        if !self.remove_simple_key() {
            return Ok(false);
        }
        self.simple_key_allowed = allow_simple_key_in_flow || self.flow_level == 0;
        self.advance_ascii(1);
        self.bump_tokens()?;
        Ok(true)
    }

    fn fetch_value(&mut self) -> Result<bool, ClaimLockError> {
        if let Some(sk) = self.simple_keys[self.flow_level].take() {
            self.roll_indent(sk.col)?;
            self.simple_key_allowed = false;
        } else {
            if self.flow_level == 0 {
                if !self.simple_key_allowed {
                    return Ok(false);
                }
                self.roll_indent(self.col)?;
            }
            self.simple_key_allowed = self.flow_level == 0;
        }
        if self.flow_level > 0 {
            self.flow_after_colon[self.flow_level] = true;
        }
        self.advance_ascii(1);
        self.bump_tokens()?;
        Ok(true)
    }

    fn fetch_anchor(&mut self, is_def: bool) -> Result<bool, ClaimLockError> {
        if !self.save_simple_key() {
            return Ok(false);
        }
        self.simple_key_allowed = false;
        self.advance_ascii(1);
        let start = self.pos;
        while self.bytes.get(self.pos).is_some_and(|&b| is_yaml_alpha(b)) {
            self.advance_ascii(1);
        }
        if self.pos == start {
            return Ok(false);
        }
        let valid_end = is_blankz(self.bytes, self.pos)
            || matches!(
                self.bytes.get(self.pos),
                Some(b'?' | b':' | b',' | b']' | b'}' | b'%' | b'@' | b'`')
            );
        if valid_end {
            let name = &self.bytes[start..self.pos];
            if is_def {
                self.merge_anchors.set_pending(name, self.line);
            } else if self.in_key_pos(self.pos, self.flow_level > 0)
                && let Some((is_plain, tag)) = self.merge_anchors.lookup(name)
            {
                self.flags.record_merge_key(is_plain, tag);
            }
            self.bump_tokens()?;
        }
        Ok(valid_end)
    }

    fn fetch_tag(&mut self) -> Result<bool, ClaimLockError> {
        if !self.save_simple_key() {
            return Ok(false);
        }
        let (tag_start, tag_line) = (self.pos, self.line);
        self.simple_key_allowed = false;
        self.bump_tokens()?;
        let Some((pos, col)) = scan_yaml_tag_end(self.bytes, self.pos, self.col) else {
            return Ok(false);
        };
        (self.pos, self.col) = (pos, col);
        let (tag, expanded_len) = self
            .tag_directives
            .classify_tag_checked(&self.bytes[tag_start..self.pos])
            .map_err(|msg| ClaimLockError::broken_target(self.target_label, msg))?;
        self.expanded_tag_bytes = self.expanded_tag_bytes.saturating_add(expanded_len);
        if self.expanded_tag_bytes > MAX_YAML_EXPANDED_TAG_BYTES {
            return Err(ClaimLockError::broken_target(
                self.target_label,
                "YAML expanded tag bytes exceed limit",
            ));
        }
        self.pending_tag = (tag != YamlScalarTag::None).then_some((tag_line, tag));
        Ok(is_blankz(self.bytes, self.pos)
            || (self.flow_level > 0 && self.bytes.get(self.pos) == Some(&b',')))
    }

    fn in_key_pos(&self, after_pos: usize, allow_adjacent_colon: bool) -> bool {
        self.pending_explicit_key
            || (self.flow_level > 0
                && self.flow_is_map[self.flow_level]
                && !self.flow_after_colon[self.flow_level])
            || followed_by_colon_bytes(self.bytes, after_pos, allow_adjacent_colon)
    }

    fn fetch_block_scalar(&mut self) -> Result<bool, ClaimLockError> {
        if !self.remove_simple_key() {
            return Ok(false);
        }
        let tag = self
            .pending_tag
            .take()
            .map_or(YamlScalarTag::None, |(_, t)| t);
        let (is_key, anchor) = (
            self.pending_explicit_key,
            self.merge_anchors.pending.take().map(|(a, _)| a),
        );
        self.simple_key_allowed = true;
        self.bump_tokens()?;
        self.advance_ascii(1);
        let Some((pos, line, col, is_merge)) =
            scan_block_scalar_bytes(self.bytes, self.pos, self.line, self.col, self.indent)
        else {
            return Ok(false);
        };
        (self.pos, self.line, self.col) = (pos, line, col);
        self.merge_anchors
            .record_scalar(&mut self.flags, is_merge, is_key, false, tag, anchor);
        Ok(true)
    }

    fn begin_scalar(&mut self) -> Result<Option<ScalarStart<'a>>, ClaimLockError> {
        if !self.save_simple_key() {
            return Ok(None);
        }
        let state = ScalarStart {
            line: self.line,
            tag: self.pending_tag.take(),
            anchor: self.merge_anchors.pending.take(),
        };
        self.simple_key_allowed = false;
        self.bump_tokens()?;
        Ok(Some(state))
    }

    fn finish_scalar_merge(
        &mut self,
        is_merge: bool,
        is_plain: bool,
        end_pos: usize,
        start: ScalarStart<'a>,
    ) -> YamlScalarTag {
        let is_map_key = followed_by_colon_bytes(self.bytes, end_pos, !is_plain);
        let tag = effective_yaml_scalar_tag(self.flow_level, start.line, start.tag, is_map_key);
        if is_merge || start.anchor.is_some() {
            let role = if is_map_key {
                YamlScalarRole::ColonMapKey
            } else if self.in_key_pos(end_pos, !is_plain) {
                YamlScalarRole::Key
            } else {
                YamlScalarRole::NonKey
            };
            let meta = YamlScalarMeta {
                is_merge,
                is_plain,
                role,
                flow_level: self.flow_level,
                scalar_line: start.line,
                tag,
            };
            self.merge_anchors
                .record_anchored_scalar(&mut self.flags, meta, start.anchor);
        }
        tag
    }

    fn fetch_flow_scalar(&mut self, single: bool) -> Result<bool, ClaimLockError> {
        let Some(start) = self.begin_scalar()? else {
            return Ok(false);
        };
        self.advance_ascii(1);
        let content_start = self.pos;
        let quote = if single { b'\'' } else { b'"' };

        while self.pos < self.bytes.len() {
            if self.col == 0 && at_doc_indicator(self.bytes, self.pos) {
                return Ok(false);
            }
            let b = self.bytes[self.pos];
            if single && b == b'\'' && self.bytes.get(self.pos + 1) == Some(&b'\'') {
                self.advance_ascii(2);
                continue;
            }
            if b == quote {
                let raw = &self.bytes[content_start..self.pos];
                self.advance_ascii(1);
                let is_merge = if single {
                    raw == b"<<"
                } else {
                    double_quoted_decodes_to_merge(raw)
                };
                if is_merge || start.anchor.is_some() {
                    self.finish_scalar_merge(is_merge, false, self.pos, start);
                }
                return Ok(true);
            }
            if !single && b == b'\\' {
                self.advance_ascii(1);
                if self.pos >= self.bytes.len() {
                    return Ok(false);
                }
                self.advance_line_or_char();
                continue;
            }
            self.advance_line_or_char();
        }
        Ok(false)
    }

    fn fetch_plain_scalar(&mut self) -> Result<bool, ClaimLockError> {
        let Some(start) = self.begin_scalar()? else {
            return Ok(false);
        };
        let (scalar_start, mut scalar_end) = (self.pos, self.pos);
        let (min_indent, mut leading_blanks) = (self.indent + 1, false);
        loop {
            if (self.col == 0 && at_doc_indicator(self.bytes, self.pos))
                || self.bytes.get(self.pos) == Some(&b'#')
            {
                break;
            }
            let seg_start = self.pos;
            if !self.scan_plain_segment(&mut leading_blanks) {
                return Ok(false);
            }
            if self.pos == seg_start {
                break;
            }
            scalar_end = self.pos;
            if !is_blank(self.bytes, self.pos) && break_len(self.bytes, self.pos) == 0 {
                break;
            }
            let Some(next) = scan_plain_whitespace_bytes(
                self.bytes,
                self.pos,
                self.line,
                self.col,
                min_indent,
                &mut leading_blanks,
            ) else {
                return Ok(false);
            };
            (self.pos, self.line, self.col) = next;
            if self.flow_level == 0 && isize::try_from(self.col).unwrap_or(isize::MAX) < min_indent
            {
                break;
            }
        }
        let raw = &self.bytes[scalar_start..scalar_end];
        let is_merge = raw == b"<<";
        let tag = if is_merge || start.tag.is_some() || start.anchor.is_some() {
            self.finish_scalar_merge(is_merge, true, scalar_end, start)
        } else {
            YamlScalarTag::None
        };
        if self.check_overwide_ints {
            check_overwide_yaml_int(true, raw, tag, self.target_label)?;
        }
        self.simple_key_allowed |= leading_blanks;
        Ok(true)
    }

    fn scan_plain_segment(&mut self, leading_blanks: &mut bool) -> bool {
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if matches!(b, b' ' | b'\t' | b'\n' | b'\r')
                || (b >= 0x80 && is_breakz(self.bytes, self.pos))
            {
                break;
            }
            if b == b':' {
                let next = self.bytes.get(self.pos + 1);
                if self.flow_level != 0
                    && matches!(next, Some(b',' | b'?' | b'[' | b']' | b'{' | b'}'))
                {
                    return false;
                }
                if is_blankz(self.bytes, self.pos + 1) {
                    break;
                }
            } else if self.flow_level != 0 && matches!(b, b',' | b'[' | b']' | b'{' | b'}') {
                break;
            }
            *leading_blanks = false;
            if b < 0x80 {
                (self.pos, self.col) = (self.pos + 1, self.col + 1);
            } else {
                self.advance_char();
            }
        }
        true
    }
}

pub(super) fn prescan_yaml_bounds_checked(
    content: &str,
    target_label: &str,
    check_overwide_ints: bool,
) -> Result<YamlPrescanFlags, ClaimLockError> {
    let mut scanner = YamlScanner::new(content.as_bytes(), target_label, check_overwide_ints);
    while scanner.fetch_next_token()? {}
    Ok(scanner.flags)
}

#[cfg(test)]
pub(super) fn prescan_yaml_bounds(content: &str, label: &str) -> Result<(), ClaimLockError> {
    prescan_yaml_bounds_checked(content, label, false).map(|_| ())
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/structured/yaml_prescan.rs"]
mod tests;
