use super::generic_strings::CommentSegmentList;
use super::multiline_scan::{
    ActiveMultiline, SingleLineQuote, advance_block_comment, is_c_splice_eol_tail,
    line_ends_with_c_splice, should_suppress_spliced_url_slash, slice_ends_with_spliced_star,
    strip_c_splice_suffix,
};
use super::raw_strings::{CppNumState, CppRawPrefixState, cpp_raw_prefix_before_splice};
use super::syntax_table::{
    C_LINE_SPLICE_STRINGS, COMMENT_BLOCK, CPP_DIGIT_SEP, CPP_RAW_STRINGS, CommentKind,
    GenericCommentSyntax, NESTED_BLOCK_COMMENTS,
};

#[derive(Debug, Clone, Copy)]
pub(super) struct EolSpliceCtx {
    pub(super) syntax: GenericCommentSyntax,
    pub(super) line_is_c_preprocessor: bool,
    pub(super) cpp_num_state: CppNumState,
    pub(super) carried_cpp_raw_prefix: CppRawPrefixState,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct CSpliceLineIn {
    pub(super) carried_quote: Option<SingleLineQuote>,
    pub(super) carried_cpp_num: CppNumState,
    pub(super) carried_cpp_raw_prefix: CppRawPrefixState,
    pub(super) pending_slash: bool,
}

#[derive(Debug, Default)]
pub(super) struct CSpliceState {
    carried_quote: Option<SingleLineQuote>,
    line_comment_splice: Option<bool>,
    pending_slash: bool,
    pending_block_star: bool,
    carried_cpp_num_state: CppNumState,
    carried_cpp_raw_prefix: CppRawPrefixState,
}

impl CSpliceState {
    pub(super) const fn new() -> Self {
        Self {
            carried_quote: None,
            line_comment_splice: None,
            pending_slash: false,
            pending_block_star: false,
            carried_cpp_num_state: CppNumState::Ready,
            carried_cpp_raw_prefix: CppRawPrefixState::None,
        }
    }

    pub(super) fn try_consume_line_comment<'a>(
        &mut self,
        line: &'a str,
    ) -> Option<(String, CommentSegmentList<'a>)> {
        let has_prefix = self.line_comment_splice?;
        let (body, continues) = match strip_c_splice_suffix(line) {
            Some(stripped) => (stripped, true),
            None => (line, false),
        };
        let allow_directive = !has_prefix;
        self.line_comment_splice = continues.then(|| has_prefix || !body.trim().is_empty());
        Some((
            String::new(),
            vec![(
                body,
                None,
                CommentKind::LineContinuation { allow_directive },
            )],
        ))
    }

    pub(super) fn begin_line(&mut self) -> CSpliceLineIn {
        CSpliceLineIn {
            carried_quote: self.carried_quote.take(),
            carried_cpp_num: std::mem::take(&mut self.carried_cpp_num_state),
            carried_cpp_raw_prefix: std::mem::take(&mut self.carried_cpp_raw_prefix),
            pending_slash: std::mem::take(&mut self.pending_slash),
        }
    }

    pub(super) fn take_pending_block_star(&mut self) -> bool {
        std::mem::take(&mut self.pending_block_star)
    }

    pub(super) fn note_unclosed_block_comment(
        &mut self,
        slice: &str,
        syntax: GenericCommentSyntax,
    ) {
        if syntax.has(C_LINE_SPLICE_STRINGS) && slice_ends_with_spliced_star(slice.as_bytes()) {
            self.pending_block_star = true;
        }
    }

    pub(super) fn step_pending_block_star<'a>(
        &mut self,
        line: &'a str,
        id: usize,
        depth: usize,
        mode: &mut ActiveMultiline,
        segments: &mut CommentSegmentList<'a>,
    ) -> Option<Result<usize, ()>> {
        let bytes = line.as_bytes();
        if is_c_splice_eol_tail(bytes, 0) {
            self.pending_block_star = true;
            segments.push((line, Some(id), CommentKind::Block));
            return Some(Err(()));
        }
        if bytes.first() == Some(&b'/') {
            segments.push((&line[..1], Some(id), CommentKind::Block));
            *mode = if depth <= 1 {
                ActiveMultiline::None
            } else {
                ActiveMultiline::BlockComment {
                    id,
                    depth: depth - 1,
                }
            };
            return Some(Ok(1));
        }
        None
    }

    pub(super) fn consume_pending_slash<'a>(
        &mut self,
        line: &'a str,
        syntax: GenericCommentSyntax,
        mode: &mut ActiveMultiline,
        next_block_id: &mut usize,
        segments: &mut CommentSegmentList<'a>,
    ) -> Option<usize> {
        let bytes = line.as_bytes();
        if is_c_splice_eol_tail(bytes, 0) {
            self.pending_slash = true;
            return None;
        }
        if bytes.first() == Some(&b'/') {
            let rest = &line[1..];
            let (body, continues) = match strip_c_splice_suffix(rest) {
                Some(stripped) => (stripped, true),
                None => (rest, false),
            };
            let doc_stripped = body.trim_start_matches(['/', '!']);
            if continues {
                self.line_comment_splice = Some(!doc_stripped.trim().is_empty());
            }
            segments.push((
                doc_stripped,
                None,
                CommentKind::LineContinuation {
                    allow_directive: true,
                },
            ));
            return None;
        }
        if syntax.has(COMMENT_BLOCK) && bytes.first() == Some(&b'*') {
            let mut depth = 1usize;
            return if let Some(rel_end) =
                advance_block_comment(&line[1..], &mut depth, syntax.has(NESTED_BLOCK_COMMENTS))
            {
                let seg_end = 1 + rel_end;
                segments.push((&line[..seg_end], None, CommentKind::Block));
                Some(seg_end)
            } else {
                let id = *next_block_id;
                *next_block_id += 1;
                *mode = ActiveMultiline::BlockComment { id, depth };
                self.note_unclosed_block_comment(&line[1..], syntax);
                segments.push((line, Some(id), CommentKind::Block));
                None
            };
        }
        Some(0)
    }

    pub(super) fn try_start_line_comment_splice<'a>(
        &mut self,
        slice: &'a str,
        segments: &mut CommentSegmentList<'a>,
    ) -> bool {
        let Some(stripped) = strip_c_splice_suffix(slice) else {
            return false;
        };
        let after_slashes = stripped[2..].trim_start_matches(['/', '!']);
        self.line_comment_splice = Some(!after_slashes.trim().is_empty());
        segments.push((stripped, None, CommentKind::Line));
        true
    }

    pub(super) fn try_step_eol_splice(
        &mut self,
        line: &str,
        pos: usize,
        ctx: EolSpliceCtx,
        code_outside: &mut String,
    ) -> Option<usize> {
        if !ctx.syntax.has(C_LINE_SPLICE_STRINGS) {
            return None;
        }
        let bytes = line.as_bytes();
        let b = bytes[pos];
        if b == b'/'
            && is_c_splice_eol_tail(bytes, pos + 1)
            && !should_suppress_spliced_url_slash(
                bytes,
                pos,
                ctx.syntax.url_suppress(),
                ctx.line_is_c_preprocessor,
            )
        {
            self.pending_slash = true;
            code_outside.push_str(&line[pos..]);
            return Some(bytes.len());
        }
        if b == b'\\' && is_c_splice_eol_tail(bytes, pos) {
            if ctx.syntax.has(CPP_DIGIT_SEP) {
                self.carried_cpp_num_state = ctx.cpp_num_state;
            }
            if ctx.syntax.has(CPP_RAW_STRINGS) {
                self.carried_cpp_raw_prefix =
                    cpp_raw_prefix_before_splice(ctx.carried_cpp_raw_prefix, bytes, pos);
            }
            code_outside.push_str(&line[pos..]);
            return Some(bytes.len());
        }
        None
    }

    pub(super) fn finish_line(
        &mut self,
        bytes: &[u8],
        syntax: GenericCommentSyntax,
        single_line_quote: Option<SingleLineQuote>,
    ) {
        if syntax.has(C_LINE_SPLICE_STRINGS)
            && let Some(q) = single_line_quote
            && line_ends_with_c_splice(bytes)
        {
            self.carried_quote = Some(q);
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/scanner/c_splice.rs"]
mod tests;
