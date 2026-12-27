use super::c_splice::{CSpliceState, EolSpliceCtx};
use super::csharp_strings::{CSharpInterpStack, try_open_csharp_double_quote};
use super::multiline_scan::{
    ActiveMultiline, QuoteCloseOutcome, SingleLineQuote, advance_block_comment,
    c_splice_backslash_pos, is_c_preprocessor_line, is_c_splice_eol_tail,
    is_generic_line_comment_start, step_multiline_quote_close, step_single_line_quote,
    try_open_dialect_delimited, try_open_triple_quote,
};
use super::raw_strings::{
    CppNumState, CppRawPrefixState, SwiftInterpStack, dotenv_value_start_pos, is_raw_r_prefix,
    is_sql_escape_string_prefix, try_open_cpp_raw_string_with_carried,
};
use super::shell_scan::ShellScanState;
use super::syntax_table::{
    C_LINE_SPLICE_STRINGS, COMMENT_BLOCK, CPP_DIGIT_SEP, CPP_RAW_STRINGS, CSHARP_VERBATIM_STRINGS,
    CommentKind, DART_RAW_PREFIX, GenericCommentSyntax, MultilineDialect, NESTED_BLOCK_COMMENTS,
    NO_WORD_APOSTROPHE, OUTSIDE_BACKSLASH_ESCAPE, SINGLE_QUOTE_BACKSLASH_ESCAPE, SWIFT_RAW_STRINGS,
    UrlSuppressMode,
};
use super::yaml_scan::{YamlLineCtx, YamlScanState, try_consume_yaml_block_scalar_line};

pub(super) type CommentSegmentList<'a> = Vec<(&'a str, Option<usize>, CommentKind)>;

#[derive(Debug)]
pub(super) struct GenericScanState {
    mode: ActiveMultiline,
    shell: ShellScanState,
    swift_interp: SwiftInterpStack,
    csharp_interp: CSharpInterpStack,
    c_splice: CSpliceState,
    yaml: YamlScanState,
    next_block_id: usize,
}

struct LineScanCtx {
    single_line_quote: Option<SingleLineQuote>,
    cpp_num_state: CppNumState,
    carried_cpp_raw_prefix: CppRawPrefixState,
    c_splice_pos: Option<usize>,
    dotenv_value_start: Option<usize>,
    yaml_line: YamlLineCtx,
    line_is_c_preprocessor: bool,
    dotenv_just_closed_quote: bool,
    saw_comment: bool,
    code_outside: String,
}

impl LineScanCtx {
    const fn new(
        yaml_line: YamlLineCtx,
        c_in: super::c_splice::CSpliceLineIn,
        c_splice_pos: Option<usize>,
        dotenv_value_start: Option<usize>,
        line_is_c_preprocessor: bool,
    ) -> Self {
        Self {
            single_line_quote: c_in.carried_quote,
            cpp_num_state: c_in.carried_cpp_num,
            carried_cpp_raw_prefix: c_in.carried_cpp_raw_prefix,
            c_splice_pos,
            dotenv_value_start,
            yaml_line,
            line_is_c_preprocessor,
            dotenv_just_closed_quote: false,
            saw_comment: false,
            code_outside: String::new(),
        }
    }

    const fn eol_splice_ctx(&self, syntax: GenericCommentSyntax) -> EolSpliceCtx {
        EolSpliceCtx {
            syntax,
            line_is_c_preprocessor: self.line_is_c_preprocessor,
            cpp_num_state: self.cpp_num_state,
            carried_cpp_raw_prefix: self.carried_cpp_raw_prefix,
        }
    }
}

impl GenericScanState {
    pub(super) const fn new() -> Self {
        Self {
            mode: ActiveMultiline::None,
            shell: ShellScanState::new(),
            swift_interp: SwiftInterpStack::new(),
            csharp_interp: CSharpInterpStack::new(),
            c_splice: CSpliceState::new(),
            yaml: YamlScanState::new(),
            next_block_id: 1,
        }
    }

    pub(super) fn extract_line_segments_in_lines<'a>(
        &mut self,
        lines: &[&'a str],
        line_idx: usize,
        syntax: GenericCommentSyntax,
    ) -> (String, CommentSegmentList<'a>) {
        if syntax.multiline() == MultilineDialect::Shell {
            return self.shell.extract_line_segments_in_lines(lines, line_idx);
        }
        self.extract_line_segments(lines[line_idx], syntax)
    }

    pub(super) fn extract_line_segments<'a>(
        &mut self,
        line: &'a str,
        syntax: GenericCommentSyntax,
    ) -> (String, CommentSegmentList<'a>) {
        if syntax.multiline() == MultilineDialect::Shell {
            return self.shell.extract_line_segments(line);
        }

        if let Some(res) = self.c_splice.try_consume_line_comment(line) {
            return res;
        }

        if try_consume_yaml_block_scalar_line(&mut self.mode, line) {
            return (line.to_owned(), Vec::new());
        }

        self.scan_line_with_modes(line, syntax)
    }

    fn step_block_comment_multiline<'a>(
        &mut self,
        line: &'a str,
        pos: usize,
        id: usize,
        mut depth: usize,
        syntax: GenericCommentSyntax,
        segments: &mut CommentSegmentList<'a>,
    ) -> Result<usize, ()> {
        if pos == 0
            && self.c_splice.take_pending_block_star()
            && let Some(res) =
                self.c_splice
                    .step_pending_block_star(line, id, depth, &mut self.mode, segments)
        {
            return res;
        }
        let nested = syntax.has(NESTED_BLOCK_COMMENTS);
        if let Some(rel_end) = advance_block_comment(&line[pos..], &mut depth, nested) {
            let end = pos + rel_end;
            segments.push((&line[pos..end], Some(id), CommentKind::Block));
            self.mode = ActiveMultiline::None;
            Ok(end)
        } else {
            self.c_splice
                .note_unclosed_block_comment(&line[pos..], syntax);
            segments.push((&line[pos..], Some(id), CommentKind::Block));
            self.mode = ActiveMultiline::BlockComment { id, depth };
            Err(())
        }
    }

    fn step_active_multiline<'a>(
        &mut self,
        line: &'a str,
        pos: usize,
        syntax: GenericCommentSyntax,
        ctx: &mut LineScanCtx,
        segments: &mut CommentSegmentList<'a>,
    ) -> Result<usize, ()> {
        let code_outside = &mut ctx.code_outside;
        match self.mode {
            ActiveMultiline::BlockComment { id, depth } => {
                self.step_block_comment_multiline(line, pos, id, depth, syntax, segments)
            }
            ActiveMultiline::CSharpInterp => {
                self.csharp_interp
                    .step_regular(line, pos, &mut self.mode, code_outside)
            }
            ActiveMultiline::CSharpVerbatimInterp => {
                self.csharp_interp
                    .step_verbatim(line, pos, &mut self.mode, code_outside)
            }
            ActiveMultiline::CSharpRaw {
                quote_count,
                dollar_count,
            } => self.csharp_interp.step_raw(
                line,
                pos,
                quote_count,
                dollar_count,
                &mut self.mode,
                code_outside,
            ),
            ActiveMultiline::CSharpInterpFormat => {
                self.csharp_interp
                    .step_format(line, pos, &mut self.mode, code_outside)
            }
            ActiveMultiline::SwiftRaw { hashes, triple } => {
                self.swift_interp
                    .step_raw(line, pos, hashes, triple, &mut self.mode, code_outside)
            }
            ActiveMultiline::YamlBlockScalar { .. } | ActiveMultiline::None => Ok(pos),
            _ => self.step_active_quote_multiline(line, pos, syntax, ctx),
        }
    }

    fn step_active_quote_multiline(
        &mut self,
        line: &str,
        pos: usize,
        syntax: GenericCommentSyntax,
        ctx: &mut LineScanCtx,
    ) -> Result<usize, ()> {
        match step_multiline_quote_close(&self.mode, line, pos, syntax, &mut ctx.code_outside) {
            QuoteCloseOutcome::Closed {
                end,
                json_like,
                dotenv,
            } => {
                if json_like {
                    self.yaml.mark_json_like_close();
                }
                if dotenv {
                    ctx.dotenv_just_closed_quote = true;
                }
                self.mode = ActiveMultiline::None;
                Ok(end)
            }
            QuoteCloseOutcome::Unclosed => Err(()),
        }
    }

    fn init_line_ctx(
        &mut self,
        line: &str,
        syntax: GenericCommentSyntax,
        started_in_multiline: bool,
    ) -> (LineScanCtx, bool) {
        let bytes = line.as_bytes();
        let line_is_c_preprocessor = syntax.url_suppress() == UrlSuppressMode::PreprocessorOnly
            && is_c_preprocessor_line(bytes);
        let c_in = self.c_splice.begin_line();
        let c_splice_pos = syntax
            .has(C_LINE_SPLICE_STRINGS)
            .then(|| c_splice_backslash_pos(bytes))
            .flatten();
        let dotenv_value_start = (syntax.multiline() == MultilineDialect::Dotenv)
            .then(|| dotenv_value_start_pos(bytes))
            .flatten();
        let yaml_line = if syntax.multiline() == MultilineDialect::Yaml {
            self.yaml.begin_line(line, started_in_multiline)
        } else {
            YamlLineCtx::at_node_start_ctx()
        };
        (
            LineScanCtx::new(
                yaml_line,
                c_in,
                c_splice_pos,
                dotenv_value_start,
                line_is_c_preprocessor,
            ),
            c_in.pending_slash,
        )
    }

    fn scan_line_with_modes<'a>(
        &mut self,
        line: &'a str,
        syntax: GenericCommentSyntax,
    ) -> (String, CommentSegmentList<'a>) {
        let bytes = line.as_bytes();
        let started_in_multiline = self.mode != ActiveMultiline::None;
        let (mut ctx, pending_slash) = self.init_line_ctx(line, syntax, started_in_multiline);
        let mut pos = 0usize;
        let mut segments: CommentSegmentList<'a> = Vec::new();

        if pending_slash {
            let Some(next_pos) = self.c_splice.consume_pending_slash(
                line,
                syntax,
                &mut self.mode,
                &mut self.next_block_id,
                &mut segments,
            ) else {
                return (ctx.code_outside, segments);
            };
            pos = next_pos;
        }

        if syntax.multiline() == MultilineDialect::Yaml
            && !started_in_multiline
            && let Some(next_pos) = self
                .yaml
                .try_consume_doc_marker_prefix(line, &mut ctx.code_outside)
        {
            pos = next_pos;
        }

        while pos < bytes.len() {
            if self.mode != ActiveMultiline::None {
                if let Ok(next_pos) =
                    self.step_active_multiline(line, pos, syntax, &mut ctx, &mut segments)
                {
                    ctx.cpp_num_state = CppNumState::Ready;
                    pos = next_pos;
                    continue;
                }
                if syntax.multiline() == MultilineDialect::Yaml {
                    self.yaml.clear_pending();
                }
                self.finish_interp_eol(syntax);
                return (ctx.code_outside, segments);
            }

            if let Some(q) = ctx.single_line_quote {
                ctx.cpp_num_state = CppNumState::Ready;
                pos = step_single_line_quote(
                    line,
                    pos,
                    q,
                    ctx.c_splice_pos,
                    &mut ctx.single_line_quote,
                    &mut ctx.code_outside,
                );
                continue;
            }

            let Some(next_pos) = self.step_code_byte(line, pos, syntax, &mut ctx, &mut segments)
            else {
                self.finish_interp_eol(syntax);
                return (ctx.code_outside, segments);
            };
            pos = next_pos;
        }

        self.c_splice
            .finish_line(bytes, syntax, ctx.single_line_quote);
        self.finish_interp_eol(syntax);
        self.finish_yaml_eol(syntax, started_in_multiline, &ctx);

        (ctx.code_outside, segments)
    }

    fn finish_yaml_eol(
        &mut self,
        syntax: GenericCommentSyntax,
        started_in_multiline: bool,
        ctx: &LineScanCtx,
    ) {
        if syntax.multiline() != MultilineDialect::Yaml {
            return;
        }
        if self.mode == ActiveMultiline::None {
            if let Some(scalar) = self.yaml.finish_line(
                &ctx.code_outside,
                started_in_multiline,
                ctx.yaml_line,
                ctx.saw_comment,
            ) {
                self.mode = scalar;
            }
        } else {
            self.yaml.clear_pending();
        }
    }

    fn finish_interp_eol(&mut self, syntax: GenericCommentSyntax) {
        if syntax.has(SWIFT_RAW_STRINGS) {
            self.swift_interp.finish_eol(&mut self.mode);
        }
        if syntax.has(CSHARP_VERBATIM_STRINGS) {
            self.csharp_interp.finish_eol(&mut self.mode);
        }
    }

    fn step_code_byte<'a>(
        &mut self,
        line: &'a str,
        pos: usize,
        syntax: GenericCommentSyntax,
        ctx: &mut LineScanCtx,
        segments: &mut CommentSegmentList<'a>,
    ) -> Option<usize> {
        let bytes = line.as_bytes();
        let b = bytes[pos];
        let dotenv_after_quote = ctx.dotenv_just_closed_quote;
        ctx.dotenv_just_closed_quote = false;

        if matches!(b, b' ' | b'\t') {
            let ws_len = bytes[pos..]
                .iter()
                .take_while(|&&c| matches!(c, b' ' | b'\t'))
                .count();
            ctx.cpp_num_state = CppNumState::Ready;
            ctx.code_outside.push_str(&line[pos..pos + ws_len]);
            return Some(pos + ws_len);
        }

        if syntax.has(OUTSIDE_BACKSLASH_ESCAPE)
            && b == b'\\'
            && pos + 1 < bytes.len()
            && let Some(escaped) = line[pos + 1..].chars().next()
        {
            ctx.code_outside.push('\\');
            ctx.code_outside.push(escaped);
            return Some(pos + 1 + escaped.len_utf8());
        }

        if syntax.has(SWIFT_RAW_STRINGS) && b == b'#' {
            return Some(SwiftInterpStack::open_hash(
                line,
                pos,
                &mut self.mode,
                &mut ctx.code_outside,
            ));
        }

        if b == b'"' {
            ctx.cpp_num_state = CppNumState::Ready;
            return Some(self.open_double_quote(line, pos, syntax, ctx));
        }

        if b == b'\'' {
            return Some(self.open_single_quote(line, pos, syntax, ctx));
        }

        if let Some((next_mode, next)) =
            try_open_dialect_delimited(line, pos, syntax, &mut ctx.code_outside)
        {
            self.mode = next_mode;
            return Some(next);
        }

        if is_generic_line_comment_start(
            bytes,
            pos,
            syntax,
            ctx.line_is_c_preprocessor,
            dotenv_after_quote,
        ) {
            ctx.saw_comment = true;
            if !(syntax.has(C_LINE_SPLICE_STRINGS)
                && b == b'/'
                && self
                    .c_splice
                    .try_start_line_comment_splice(&line[pos..], segments))
            {
                segments.push((&line[pos..], None, CommentKind::Line));
            }
            return Some(bytes.len());
        }

        if syntax.has(COMMENT_BLOCK) && b == b'/' && bytes.get(pos + 1) == Some(&b'*') {
            ctx.cpp_num_state = CppNumState::Ready;
            return self.handle_block_comment_open(line, pos, syntax, segments);
        }

        if let Some(next_pos) = self.c_splice.try_step_eol_splice(
            line,
            pos,
            ctx.eol_splice_ctx(syntax),
            &mut ctx.code_outside,
        ) {
            return Some(next_pos);
        }

        Some(self.step_code_byte_tail(line, pos, syntax, ctx))
    }

    fn step_code_byte_tail(
        &mut self,
        line: &str,
        pos: usize,
        syntax: GenericCommentSyntax,
        ctx: &mut LineScanCtx,
    ) -> usize {
        let b = line.as_bytes()[pos];
        if syntax.has(SWIFT_RAW_STRINGS)
            && !self.swift_interp.is_empty()
            && let Some(next_pos) =
                self.swift_interp
                    .try_step_paren(b, pos, &mut self.mode, &mut ctx.code_outside)
        {
            return next_pos;
        }
        if syntax.has(CSHARP_VERBATIM_STRINGS)
            && !self.csharp_interp.is_empty()
            && let Some(next_pos) = self.csharp_interp.try_step_interp_token(
                line,
                pos,
                &mut self.mode,
                &mut ctx.code_outside,
            )
        {
            return next_pos;
        }
        if syntax.multiline() == MultilineDialect::Yaml {
            return self.yaml.step_non_quote_byte(
                line,
                pos,
                &mut ctx.yaml_line,
                &mut ctx.code_outside,
            );
        }
        if syntax.has(CPP_DIGIT_SEP) {
            ctx.cpp_num_state = ctx.cpp_num_state.advance(b);
        }
        if b.is_ascii() {
            ctx.code_outside.push(char::from(b));
            return pos + 1;
        }
        let ch = line[pos..].chars().next().unwrap_or(' ');
        ctx.code_outside.push(ch);
        pos + ch.len_utf8()
    }

    fn open_double_quote(
        &mut self,
        line: &str,
        pos: usize,
        syntax: GenericCommentSyntax,
        ctx: &mut LineScanCtx,
    ) -> usize {
        let bytes = line.as_bytes();
        if syntax.has(CPP_RAW_STRINGS)
            && let Some((close_seq, next)) = try_open_cpp_raw_string_with_carried(
                line,
                pos,
                ctx.carried_cpp_raw_prefix,
                &mut ctx.code_outside,
            )
        {
            self.mode = ActiveMultiline::DelimitedRaw(close_seq);
            return next;
        }
        if syntax.has(CSHARP_VERBATIM_STRINGS)
            && let Some((next_mode, next)) =
                try_open_csharp_double_quote(line, pos, &mut ctx.code_outside)
        {
            self.mode = next_mode;
            return next;
        }
        if let Some((next_mode, next)) =
            try_open_triple_quote(bytes, pos, b'"', syntax, &mut ctx.code_outside)
        {
            self.mode = next_mode;
            return next;
        }
        if syntax.has(SWIFT_RAW_STRINGS) {
            self.mode = ActiveMultiline::SwiftRaw {
                hashes: 0,
                triple: false,
            };
            ctx.code_outside.push('"');
            return pos + 1;
        }
        match syntax.multiline() {
            MultilineDialect::Yaml => {
                if ctx.yaml_line.at_node_start() {
                    ctx.yaml_line.mark_non_plain();
                    self.yaml.clear_pending();
                    self.yaml.clear_json_like_close();
                    self.mode = ActiveMultiline::QuoteBackslash(b'"');
                }
            }
            MultilineDialect::Dotenv => {
                if ctx.dotenv_value_start == Some(pos) {
                    self.mode = ActiveMultiline::QuoteBackslash(b'"');
                }
            }
            MultilineDialect::Sql => self.mode = ActiveMultiline::DoubleQuoteDoubled,
            MultilineDialect::Php => self.mode = ActiveMultiline::QuoteBackslash(b'"'),
            _ => {
                let is_raw = syntax.has(DART_RAW_PREFIX) && is_raw_r_prefix(bytes, pos);
                ctx.single_line_quote = Some(SingleLineQuote {
                    quote: b'"',
                    backslash_escape: !is_raw,
                    escaped: false,
                });
            }
        }
        ctx.code_outside.push('"');
        pos + 1
    }

    fn open_single_quote(
        &mut self,
        line: &str,
        pos: usize,
        syntax: GenericCommentSyntax,
        ctx: &mut LineScanCtx,
    ) -> usize {
        let bytes = line.as_bytes();
        if let Some((next_mode, next)) =
            try_open_triple_quote(bytes, pos, b'\'', syntax, &mut ctx.code_outside)
        {
            self.mode = next_mode;
            ctx.cpp_num_state = CppNumState::Ready;
            return next;
        }
        if syntax.multiline() == MultilineDialect::Yaml {
            if ctx.yaml_line.at_node_start() {
                ctx.yaml_line.mark_non_plain();
                self.yaml.clear_pending();
                self.yaml.clear_json_like_close();
                self.mode = ActiveMultiline::SingleQuoteDoubled;
            }
            ctx.code_outside.push('\'');
            return pos + 1;
        }
        if syntax.multiline() == MultilineDialect::Dotenv {
            if ctx.dotenv_value_start == Some(pos) {
                self.mode = ActiveMultiline::SingleQuoteRaw;
            }
            ctx.code_outside.push('\'');
            return pos + 1;
        }
        let is_dart_raw = syntax.has(DART_RAW_PREFIX) && is_raw_r_prefix(bytes, pos);
        if syntax.has(CPP_DIGIT_SEP) {
            let splice_tail =
                syntax.has(C_LINE_SPLICE_STRINGS) && is_c_splice_eol_tail(bytes, pos + 1);
            if ctx.cpp_num_state.try_step_digit_sep(
                bytes,
                pos,
                syntax.has(C_LINE_SPLICE_STRINGS),
                splice_tail,
            ) {
                ctx.code_outside.push('\'');
                return pos + 1;
            }
        } else if !is_dart_raw
            && !syntax.has(NO_WORD_APOSTROPHE)
            && line[..pos]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_alphanumeric() || c == '_')
        {
            ctx.code_outside.push('\'');
            return pos + 1;
        }
        match syntax.multiline() {
            MultilineDialect::Sql => {
                self.mode = if is_sql_escape_string_prefix(bytes, pos) {
                    ActiveMultiline::SqlEscapeString
                } else {
                    ActiveMultiline::SingleQuoteDoubled
                };
            }
            MultilineDialect::Php => self.mode = ActiveMultiline::QuoteBackslash(b'\''),
            _ => {
                ctx.single_line_quote = Some(SingleLineQuote {
                    quote: b'\'',
                    backslash_escape: !is_dart_raw && syntax.has(SINGLE_QUOTE_BACKSLASH_ESCAPE),
                    escaped: false,
                });
            }
        }
        ctx.code_outside.push('\'');
        pos + 1
    }

    fn handle_block_comment_open<'a>(
        &mut self,
        line: &'a str,
        pos: usize,
        syntax: GenericCommentSyntax,
        segments: &mut CommentSegmentList<'a>,
    ) -> Option<usize> {
        let mut depth = 1usize;
        let nested = syntax.has(NESTED_BLOCK_COMMENTS);
        if let Some(rel_end) = advance_block_comment(&line[pos + 2..], &mut depth, nested) {
            let seg_end = pos + 2 + rel_end;
            segments.push((&line[pos..seg_end], None, CommentKind::Block));
            Some(seg_end)
        } else {
            let id = self.next_block_id;
            self.next_block_id += 1;
            self.mode = ActiveMultiline::BlockComment { id, depth };
            self.c_splice
                .note_unclosed_block_comment(&line[pos + 2..], syntax);
            segments.push((&line[pos..], Some(id), CommentKind::Block));
            None
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/scanner/generic_strings.rs"]
mod tests;
