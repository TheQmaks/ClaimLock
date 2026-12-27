use serde::de::DeserializeOwned;

use crate::errors::ClaimLockError;

use super::prescan::{MAX_PRESCAN_TOKENS, depth_limit_error, format_toml_error, node_limit_error};
use super::toml_lexer::{
    AotTracker, KEY_HASH_ROOT, TomlLexer, TomlTok, hash_empty_key_segment, hash_toml_key_segment,
};
use super::{MAX_STRUCTURED_DEPTH, MAX_STRUCTURED_NODES};

/// Matches `toml::de::parser::LIMIT` (`RecursionGuard` cap in `toml` 1.2.x).
const TOML_PARSER_RECURSION_LIMIT: usize = 80;

/// Structural ceilings enforced by [`prescan_toml_bounds_with_limits`] before `toml` allocates
/// its in-memory token/event buffers and `DeTable`.
#[derive(Clone, Copy)]
pub(crate) struct TomlPrescanLimits {
    pub(crate) depth: usize,
    pub(crate) tokens: usize,
    pub(crate) raw_tokens: usize,
    pub(crate) dots_and_braces: usize,
    pub(crate) table_headers: usize,
}

impl TomlPrescanLimits {
    const fn new(
        depth: usize,
        tokens: usize,
        raw_tokens: usize,
        dots_and_braces: usize,
        table_headers: usize,
    ) -> Self {
        Self {
            depth,
            tokens,
            raw_tokens,
            dots_and_braces,
            table_headers,
        }
    }
    pub(crate) const STRUCTURED: Self = Self::new(
        MAX_STRUCTURED_DEPTH,
        MAX_PRESCAN_TOKENS,
        MAX_PRESCAN_TOKENS * 3,
        MAX_STRUCTURED_NODES,
        MAX_STRUCTURED_NODES,
    );
    pub(crate) const CONFIG: Self = Self::new(16, 32_768, 200_000, 1_024, 1_024);
    pub(crate) const LOCKFILE: Self = Self::new(16, 1_000_000, 3_000_000, 1_024, 160_000);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TomlPrescanViolation {
    Depth(usize),
    Complexity,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum InlineState {
    Key,
    Equals,
    Value,
    Comma,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TomlFrameKind {
    Array(bool),
    Inline(InlineState, usize),
}

impl TomlFrameKind {
    const NEW_ARRAY: Self = Self::Array(false);
    const NEW_INLINE: Self = Self::Inline(InlineState::Key, 0);
}

#[derive(Clone, Copy)]
struct TomlFrame {
    kind: TomlFrameKind,
    saved_key_dots: usize,
}

#[derive(Clone, Copy)]
enum DotKeyContext {
    Header { is_array: bool },
    TopLevel,
    InlineTable,
}

struct KeyPath {
    dots: usize,
    aot_extra: usize,
    prefix_hash: Option<u64>,
}

struct TomlCounters {
    tokens: usize,
    raw_tokens: usize,
    dots_and_braces: usize,
    containers: usize,
    header_segments: usize,
    header_depth: usize,
    header_prefix_hash: Option<u64>,
    pending_aot: bool,
    frames_len: usize,
    active_key_dots: usize,
}

impl Default for TomlCounters {
    fn default() -> Self {
        Self {
            tokens: 0,
            raw_tokens: 0,
            dots_and_braces: 0,
            containers: 0,
            header_segments: 0,
            header_depth: 0,
            header_prefix_hash: Some(KEY_HASH_ROOT),
            pending_aot: false,
            frames_len: 0,
            active_key_dots: 0,
        }
    }
}

/// Bounded-memory iterative mirror of `toml_parser::parser::document` + `toml`'s
/// `RecursionGuard`, ensuring compound `DeTable`/`DeArray` depth, container counts, and lexer
/// token allocations cannot desynchronize even under syntax error recovery.
struct TomlPrescanParser<'a> {
    lexer: TomlLexer<'a>,
    limits: TomlPrescanLimits,
    state: TomlCounters,
    aot: AotTracker,
    frames: [TomlFrame; TOML_PARSER_RECURSION_LIMIT],
}

impl<'a> TomlPrescanParser<'a> {
    fn new(content: &'a str, limits: TomlPrescanLimits) -> Self {
        Self {
            lexer: TomlLexer::new(content),
            limits,
            state: TomlCounters::default(),
            aot: AotTracker::default(),
            frames: [TomlFrame {
                kind: TomlFrameKind::NEW_ARRAY,
                saved_key_dots: 0,
            }; TOML_PARSER_RECURSION_LIMIT],
        }
    }

    fn charge(counter: &mut usize, limit: usize) -> Result<(), TomlPrescanViolation> {
        *counter += 1;
        if *counter > limit {
            return Err(TomlPrescanViolation::Complexity);
        }
        Ok(())
    }

    fn check_depth(&self, depth: usize) -> Result<(), TomlPrescanViolation> {
        if depth > self.limits.depth {
            return Err(TomlPrescanViolation::Depth(self.limits.depth));
        }
        Ok(())
    }

    fn total_depth(&self, extra_dots: usize) -> usize {
        self.state.header_depth + self.state.frames_len + self.state.active_key_dots + extra_dots
    }

    fn check_dot_key(
        &self,
        ctx: DotKeyContext,
        dots: usize,
        aot_extra: usize,
    ) -> Result<(), TomlPrescanViolation> {
        let depth = match ctx {
            DotKeyContext::Header { is_array } => dots + 1 + usize::from(is_array) + aot_extra,
            DotKeyContext::TopLevel => self.total_depth(dots + aot_extra),
            DotKeyContext::InlineTable => self.total_depth(dots),
        };
        self.check_depth(depth)
    }

    fn next_tok_slice(&mut self) -> Result<(TomlTok, &'a [u8]), TomlPrescanViolation> {
        let (tok, slice) = self.lexer.next_raw_span();
        if tok != TomlTok::Eof {
            Self::charge(&mut self.state.raw_tokens, self.limits.raw_tokens)?;
        }
        if matches!(
            tok,
            TomlTok::Dot | TomlTok::Equals | TomlTok::Comma | TomlTok::LBracket | TomlTok::LBrace
        ) {
            Self::charge(&mut self.state.tokens, self.limits.tokens)?;
        }
        if matches!(tok, TomlTok::Dot | TomlTok::LBrace) {
            Self::charge(&mut self.state.dots_and_braces, self.limits.dots_and_braces)?;
        }
        Ok((tok, slice))
    }

    fn next_tok(&mut self) -> Result<TomlTok, TomlPrescanViolation> {
        Ok(self.next_tok_slice()?.0)
    }

    fn consume_if(&mut self, expected: TomlTok) -> Result<bool, TomlPrescanViolation> {
        if self.lexer.peek() == expected {
            self.next_tok()?;
            return Ok(true);
        }
        Ok(false)
    }

    fn skip_comment_nl(&mut self) -> Result<(), TomlPrescanViolation> {
        let _ = self.consume_if(TomlTok::Newline)?;
        Ok(())
    }

    fn skip_to_eol(&mut self) -> Result<(), TomlPrescanViolation> {
        loop {
            match self.next_tok()? {
                TomlTok::Newline | TomlTok::Eof => return Ok(()),
                TomlTok::Comment => return self.skip_comment_nl(),
                _ => {}
            }
        }
    }

    fn charge_synthetic_container(
        &mut self,
        is_inline: bool,
        saved_dots: usize,
    ) -> Result<(), TomlPrescanViolation> {
        Self::charge(&mut self.state.tokens, self.limits.tokens)?;
        Self::charge(&mut self.state.containers, self.limits.table_headers)?;
        if is_inline {
            Self::charge(&mut self.state.dots_and_braces, self.limits.dots_and_braces)?;
        }
        self.check_depth(self.total_depth(saved_dots) + 1)
    }

    fn on_scalar(&mut self, first: TomlTok) -> Result<(), TomlPrescanViolation> {
        if first == TomlTok::String {
            return Ok(());
        }
        loop {
            match self.lexer.peek() {
                TomlTok::Dot | TomlTok::Atom => {
                    self.next_tok()?;
                }
                TomlTok::Ws if self.lexer.peek_second() == TomlTok::Atom => {
                    // Preserves valid space-separated RFC 3339 datetimes (`1979-05-27 07:32:00`).
                    self.next_tok()?;
                    self.next_tok()?;
                }
                _ => return Ok(()),
            }
        }
    }

    fn advance_dot(
        &self,
        ctx: DotKeyContext,
        base_seg: usize,
        key: &mut KeyPath,
    ) -> Result<(), TomlPrescanViolation> {
        if !matches!(ctx, DotKeyContext::InlineTable)
            && self.aot.is_aot_prefix(key.prefix_hash, base_seg + key.dots)
        {
            key.aot_extra += 1;
        }
        key.dots += 1;
        self.check_dot_key(ctx, key.dots, key.aot_extra)
    }

    fn consume_key_segment(
        &mut self,
        ctx: DotKeyContext,
        base_seg: usize,
        key: &mut KeyPath,
    ) -> Result<bool, TomlPrescanViolation> {
        let track = !matches!(ctx, DotKeyContext::InlineTable);
        loop {
            match self.lexer.peek() {
                TomlTok::Ws => {
                    self.next_tok()?;
                }
                TomlTok::Dot => {
                    self.next_tok()?;
                    if track {
                        key.prefix_hash = hash_empty_key_segment(key.prefix_hash);
                    }
                    self.advance_dot(ctx, base_seg, key)?;
                }
                TomlTok::String | TomlTok::Atom => {
                    let (tok, slice) = self.next_tok_slice()?;
                    if track {
                        key.prefix_hash = hash_toml_key_segment(key.prefix_hash, tok, slice);
                    }
                    return Ok(true);
                }
                _ => {
                    if track {
                        key.prefix_hash = hash_empty_key_segment(key.prefix_hash);
                    }
                    return Ok(false);
                }
            }
        }
    }

    fn parse_dot_keys_tail(
        &mut self,
        ctx: DotKeyContext,
        base_seg: usize,
        key: &mut KeyPath,
    ) -> Result<(), TomlPrescanViolation> {
        self.consume_if(TomlTok::Ws)?;
        while self.consume_if(TomlTok::Dot)? {
            self.advance_dot(ctx, base_seg, key)?;
            if !self.consume_key_segment(ctx, base_seg, key)? {
                break;
            }
            self.consume_if(TomlTok::Ws)?;
        }
        Ok(())
    }

    fn parse_dot_keys_from_first(
        &mut self,
        ctx: DotKeyContext,
        base_seg: usize,
        start_hash: Option<u64>,
        first: (TomlTok, &'a [u8]),
    ) -> Result<KeyPath, TomlPrescanViolation> {
        let track = !matches!(ctx, DotKeyContext::InlineTable);
        let mut key = KeyPath {
            dots: 0,
            aot_extra: 0,
            prefix_hash: start_hash,
        };
        if first.0 == TomlTok::Dot {
            if track {
                key.prefix_hash = hash_empty_key_segment(key.prefix_hash);
            }
            self.advance_dot(ctx, base_seg, &mut key)?;
            if self.consume_key_segment(ctx, base_seg, &mut key)? {
                self.parse_dot_keys_tail(ctx, base_seg, &mut key)?;
            }
        } else {
            if track {
                key.prefix_hash = hash_toml_key_segment(key.prefix_hash, first.0, first.1);
            }
            self.parse_dot_keys_tail(ctx, base_seg, &mut key)?;
        }
        Ok(key)
    }

    fn ignore_to_value_close(
        &mut self,
        open_tok: TomlTok,
        depth_base: Option<usize>,
    ) -> Result<(), TomlPrescanViolation> {
        let closing = if open_tok == TomlTok::LBrace {
            TomlTok::RBrace
        } else {
            TomlTok::RBracket
        };
        let (mut arr, mut tbl): (usize, usize) = (0, 0);
        loop {
            match self.next_tok()? {
                TomlTok::Comment => self.skip_comment_nl()?,
                tok @ (TomlTok::LBracket | TomlTok::LBrace) => {
                    if tok == TomlTok::LBracket {
                        arr = arr.saturating_add(1);
                    } else {
                        tbl = tbl.saturating_add(1);
                    }
                    if let Some(base) = depth_base {
                        if tok == TomlTok::LBracket {
                            Self::charge(&mut self.state.containers, self.limits.table_headers)?;
                        }
                        self.check_depth(base.saturating_add(arr).saturating_add(tbl))?;
                    }
                }
                TomlTok::RBracket if arr == 0 && closing == TomlTok::RBracket => return Ok(()),
                TomlTok::RBracket => arr = arr.saturating_sub(1),
                TomlTok::RBrace if tbl == 0 && closing == TomlTok::RBrace => return Ok(()),
                TomlTok::RBrace => tbl = tbl.saturating_sub(1),
                TomlTok::Eof => return Ok(()),
                _ => {}
            }
        }
    }

    fn open_container(
        &mut self,
        open_tok: TomlTok,
        saved_key_dots: usize,
    ) -> Result<(), TomlPrescanViolation> {
        let is_inline = open_tok == TomlTok::LBrace;
        if !is_inline {
            Self::charge(&mut self.state.containers, self.limits.table_headers)?;
        }
        let next_depth = self.total_depth(saved_key_dots) + 1;
        self.check_depth(next_depth)?;
        if self.state.frames_len >= TOML_PARSER_RECURSION_LIMIT {
            return self.ignore_to_value_close(open_tok, Some(next_depth));
        }
        let kind = if is_inline {
            TomlFrameKind::NEW_INLINE
        } else {
            TomlFrameKind::NEW_ARRAY
        };
        self.frames[self.state.frames_len] = TomlFrame {
            kind,
            saved_key_dots,
        };
        self.state.frames_len += 1;
        self.state.active_key_dots += saved_key_dots;
        Ok(())
    }

    fn on_table(&mut self) -> Result<(), TomlPrescanViolation> {
        Self::charge(&mut self.state.containers, self.limits.table_headers)?;
        let open_is_array = self.consume_if(TomlTok::LBracket)?;
        // Unclosed `[[` keeps `toml::de::parser::document::on_table` in `is_array = true` until
        // the next `]` or `]]`, turning a following `[k]` header into an array-of-tables.
        let is_array = open_is_array || self.state.pending_aot;
        let ctx = DotKeyContext::Header { is_array };
        let mut key = KeyPath {
            dots: 0,
            aot_extra: 0,
            prefix_hash: Some(KEY_HASH_ROOT),
        };
        self.check_dot_key(ctx, 0, 0)?;
        if self.consume_key_segment(ctx, 0, &mut key)? {
            self.parse_dot_keys_tail(ctx, 0, &mut key)?;
        }
        if !is_array && self.aot.is_aot_prefix(key.prefix_hash, key.dots) {
            key.aot_extra += 1;
            self.check_dot_key(ctx, key.dots, key.aot_extra)?;
        }
        self.consume_if(TomlTok::Ws)?;
        let closed = if self.consume_if(TomlTok::RBracket)? {
            !open_is_array || self.consume_if(TomlTok::RBracket)?
        } else {
            false
        };
        if closed {
            self.state.pending_aot = false;
            self.state.header_segments = key.dots + 1;
            self.state.header_depth = key.dots + 1 + usize::from(is_array) + key.aot_extra;
            self.state.header_prefix_hash = key.prefix_hash;
            if is_array {
                self.aot.record(key.prefix_hash, key.dots);
            }
        } else if open_is_array {
            self.state.pending_aot = true;
        }
        self.skip_to_eol()
    }

    fn on_expression(&mut self, first: (TomlTok, &'a [u8])) -> Result<(), TomlPrescanViolation> {
        let base_seg = self.state.header_segments;
        let key = self.parse_dot_keys_from_first(
            DotKeyContext::TopLevel,
            base_seg,
            self.state.header_prefix_hash,
            first,
        )?;
        let mut eff_dots = key.dots + key.aot_extra;
        if self.aot.is_aot_prefix(key.prefix_hash, base_seg + key.dots) {
            eff_dots += 1;
            self.check_depth(self.total_depth(eff_dots))?;
        }
        if self.state.pending_aot {
            self.check_depth(key.dots + 2 + self.aot.any_count_up_to(key.dots))?;
        }
        self.consume_if(TomlTok::Ws)?;
        if self.consume_if(TomlTok::Equals)? {
            self.consume_if(TomlTok::Ws)?;
            self.parse_value(eff_dots)?;
        }
        self.skip_to_eol()
    }

    fn parse_value(&mut self, saved_dots: usize) -> Result<(), TomlPrescanViolation> {
        while self.consume_if(TomlTok::Equals)? {}
        match self.lexer.peek() {
            TomlTok::Comment | TomlTok::Comma | TomlTok::Newline | TomlTok::Eof | TomlTok::Ws => {
                Ok(())
            }
            TomlTok::RBrace | TomlTok::RBracket => {
                let tok = self.next_tok()?;
                self.charge_synthetic_container(tok == TomlTok::RBrace, saved_dots)
            }
            TomlTok::String | TomlTok::Dot | TomlTok::Atom => {
                let first = self.next_tok()?;
                self.on_scalar(first)
            }
            TomlTok::LBrace | TomlTok::LBracket => {
                let tok = self.next_tok()?;
                self.open_container(tok, saved_dots)?;
                self.run_containers()
            }
            TomlTok::Equals => unreachable!("extra `=` tokens consumed above"),
        }
    }

    fn run_containers(&mut self) -> Result<(), TomlPrescanViolation> {
        while self.state.frames_len > 0 {
            let idx = self.state.frames_len - 1;
            match self.frames[idx].kind {
                TomlFrameKind::Array(needs_comma) => self.step_array(idx, needs_comma)?,
                TomlFrameKind::Inline(state, dots) => self.step_inline_table(idx, state, dots)?,
            }
        }
        Ok(())
    }

    fn step_array(&mut self, idx: usize, needs_comma: bool) -> Result<(), TomlPrescanViolation> {
        let tok = self.next_tok()?;
        match tok {
            TomlTok::Comment => self.skip_comment_nl()?,
            TomlTok::Eof => (self.state.frames_len, self.state.active_key_dots) = (0, 0),
            TomlTok::Comma if needs_comma => self.frames[idx].kind = TomlFrameKind::NEW_ARRAY,
            TomlTok::Ws | TomlTok::Newline | TomlTok::Equals | TomlTok::Comma => {}
            TomlTok::LBrace | TomlTok::LBracket => {
                self.frames[idx].kind = TomlFrameKind::Array(true);
                self.open_container(tok, 0)?;
            }
            TomlTok::RBrace => {
                self.frames[idx].kind = TomlFrameKind::Array(true);
                self.charge_synthetic_container(true, 0)?;
            }
            TomlTok::RBracket => {
                self.state.frames_len -= 1;
                self.state.active_key_dots -= self.frames[self.state.frames_len].saved_key_dots;
            }
            TomlTok::String | TomlTok::Dot | TomlTok::Atom => {
                if needs_comma {
                    Self::charge(&mut self.state.tokens, self.limits.tokens)?;
                }
                self.on_scalar(tok)?;
                self.frames[idx].kind = TomlFrameKind::Array(true);
            }
        }
        Ok(())
    }

    fn step_inline_table(
        &mut self,
        idx: usize,
        state: InlineState,
        local_key_dots: usize,
    ) -> Result<(), TomlPrescanViolation> {
        let (tok, slice) = self.next_tok_slice()?;
        match tok {
            TomlTok::Comment => self.skip_comment_nl()?,
            TomlTok::Eof => (self.state.frames_len, self.state.active_key_dots) = (0, 0),
            TomlTok::Comma if state == InlineState::Comma => {
                self.frames[idx].kind = TomlFrameKind::NEW_INLINE;
            }
            TomlTok::RBracket if state == InlineState::Value => {
                self.frames[idx].kind = TomlFrameKind::Inline(InlineState::Comma, 0);
                self.charge_synthetic_container(false, local_key_dots)?;
            }
            TomlTok::Equals if matches!(state, InlineState::Key | InlineState::Equals) => {
                let dots = if state == InlineState::Equals {
                    local_key_dots
                } else {
                    0
                };
                self.frames[idx].kind = TomlFrameKind::Inline(InlineState::Value, dots);
            }
            TomlTok::Ws
            | TomlTok::Newline
            | TomlTok::Comma
            | TomlTok::RBracket
            | TomlTok::Equals => {}
            TomlTok::LBrace | TomlTok::LBracket => match state {
                InlineState::Key | InlineState::Comma => self.ignore_to_value_close(tok, None)?,
                InlineState::Equals | InlineState::Value => {
                    self.frames[idx].kind = TomlFrameKind::Inline(InlineState::Comma, 0);
                    self.open_container(tok, local_key_dots)?;
                }
            },
            TomlTok::RBrace => {
                self.state.frames_len -= 1;
                self.state.active_key_dots -= self.frames[self.state.frames_len].saved_key_dots;
            }
            TomlTok::String | TomlTok::Dot | TomlTok::Atom => match state {
                InlineState::Key | InlineState::Comma => {
                    if state == InlineState::Comma {
                        Self::charge(&mut self.state.tokens, self.limits.tokens)?;
                    }
                    let key = self.parse_dot_keys_from_first(
                        DotKeyContext::InlineTable,
                        0,
                        None,
                        (tok, slice),
                    )?;
                    self.frames[idx].kind = TomlFrameKind::Inline(InlineState::Equals, key.dots);
                }
                InlineState::Equals | InlineState::Value => {
                    if state == InlineState::Equals {
                        Self::charge(&mut self.state.tokens, self.limits.tokens)?;
                    }
                    self.on_scalar(tok)?;
                    self.frames[idx].kind = TomlFrameKind::Inline(InlineState::Comma, 0);
                }
            },
        }
        Ok(())
    }

    fn parse_document(&mut self) -> Result<(), TomlPrescanViolation> {
        loop {
            let (tok, slice) = self.next_tok_slice()?;
            match tok {
                TomlTok::Ws | TomlTok::Newline => {}
                TomlTok::Comment => self.skip_comment_nl()?,
                TomlTok::Eof => return Ok(()),
                TomlTok::LBracket => self.on_table()?,
                TomlTok::RBracket | TomlTok::Comma | TomlTok::RBrace | TomlTok::LBrace => {
                    self.skip_to_eol()?;
                }
                TomlTok::String | TomlTok::Atom | TomlTok::Dot => {
                    self.on_expression((tok, slice))?;
                }
                TomlTok::Equals => {
                    self.consume_if(TomlTok::Ws)?;
                    self.parse_value(0)?;
                    self.skip_to_eol()?;
                }
            }
        }
    }
}

/// Bounded-memory linear pre-scan enforcing compound TOML nesting depth (table headers +
/// per-prefix array-of-tables layers + containers + dotted keys), structural and raw lexer token
/// counts, dotted-key / inline-table count, and container/table-header count before `toml`
/// builds its `DeTable`.
pub(super) fn prescan_toml_bounds_with_limits(
    content: &str,
    limits: TomlPrescanLimits,
) -> Result<(), TomlPrescanViolation> {
    TomlPrescanParser::new(content, limits).parse_document()
}

/// Pre-scans and deserializes a TOML metadata file (`.claimlock.toml` / `claimlock.lock`) with
/// structural bounds and bounded error messages.
pub(crate) fn parse_bounded_toml<T: DeserializeOwned>(
    content: &str,
    limits: TomlPrescanLimits,
) -> Result<T, String> {
    prescan_toml_bounds_with_limits(content, limits).map_err(|violation| match violation {
        TomlPrescanViolation::Depth(max) => format!("TOML nesting depth exceeds limit of {max}"),
        TomlPrescanViolation::Complexity => {
            "TOML structure exceeds maximum complexity limit".to_owned()
        }
    })?;
    toml::from_str::<T>(content).map_err(|err| format_toml_error(err, content))
}

/// Bounded-memory linear pre-scan enforcing structured TOML nesting depth and structural bounds
/// before `toml::Deserializer::parse` eagerly allocates its `DeTable`.
pub(super) fn prescan_toml_bounds(content: &str, target_label: &str) -> Result<(), ClaimLockError> {
    prescan_toml_bounds_with_limits(content, TomlPrescanLimits::STRUCTURED).map_err(|violation| {
        match violation {
            TomlPrescanViolation::Depth(_) => depth_limit_error(target_label, "TOML"),
            TomlPrescanViolation::Complexity => node_limit_error(target_label),
        }
    })
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/structured/toml_prescan.rs"]
mod tests;
