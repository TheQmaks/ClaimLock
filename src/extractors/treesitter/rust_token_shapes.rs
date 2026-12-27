use tree_sitter::Node;

use crate::extractors::languages::node_text;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TokenNsHint {
    Any,
    ValueOnly,
    TypeOnly,
    TypeOrConst,
}

pub(super) fn is_rust_comment_kind(kind: &str) -> bool {
    matches!(kind, "line_comment" | "block_comment")
}

pub(super) fn is_rust_path_seg_kind(kind: &str) -> bool {
    matches!(kind, "identifier" | "crate" | "self" | "super")
}

pub(super) fn next_non_comment_idx(toks: &[Node<'_>], mut idx: usize) -> usize {
    while idx < toks.len() && is_rust_comment_kind(toks[idx].kind()) {
        idx += 1;
    }
    idx
}

pub(super) fn prev_non_comment_idx(toks: &[Node<'_>], mut idx: usize) -> Option<usize> {
    while idx > 0 {
        idx -= 1;
        if !is_rust_comment_kind(toks[idx].kind()) {
            return Some(idx);
        }
    }
    None
}

pub(super) fn is_delimited_token_tree(tt: Node<'_>, delim: &str) -> bool {
    let mut cur = tt.walk();
    tt.children(&mut cur)
        .find(|c| !is_rust_comment_kind(c.kind()))
        .is_some_and(|c| !c.is_named() && c.kind() == delim)
}

pub(super) fn is_braced_token_tree(tt: Node<'_>) -> bool {
    is_delimited_token_tree(tt, "{")
}

pub(super) fn is_rust_token_non_ref_ident(
    toks: &[Node<'_>],
    tok_start: usize,
    after_end: usize,
    in_struct_lit_braces: bool,
) -> bool {
    if let Some(prev_idx) = prev_non_comment_idx(toks, tok_start) {
        let prev_kind = toks[prev_idx].kind();
        if prev_kind == "'" {
            return true;
        }
        if prev_kind == "."
            && prev_non_comment_idx(toks, prev_idx).is_none_or(|pp| toks[pp].kind() != ".")
        {
            return true;
        }
    }
    in_struct_lit_braces
        && after_end < toks.len()
        && toks[after_end].kind() == ":"
        && toks.get(after_end + 1).is_none_or(|n| n.kind() != ":")
}

#[derive(Default)]
pub(super) struct TurbofishMeta {
    pub(super) calls: Vec<bool>,
    pub(super) struct_starts: Vec<bool>,
    pub(super) struct_closes: Vec<bool>,
}

fn close_turbofish_delims(
    toks: &[Node<'_>],
    idx: usize,
    src: &[u8],
    depth: &mut usize,
    stack: &mut Vec<(usize, usize)>,
    meta: &mut TurbofishMeta,
) {
    let kind = toks[idx].kind();
    let dec = if kind == ">>" {
        (*depth).min(2)
    } else {
        usize::from(*depth > 0)
    };
    if dec == 0 {
        return;
    }
    let next_node = toks.get(next_non_comment_idx(toks, idx + 1)).copied();
    let followed_by_paren =
        next_node.is_some_and(|n| n.kind() == "token_tree" && is_delimited_token_tree(n, "("));
    let brace_node = next_node.filter(|n| n.kind() == "token_tree" && is_braced_token_tree(*n));
    for step in 0..dec {
        *depth = depth.saturating_sub(1);
        if let Some(&(_, open_depth)) = stack.last()
            && *depth == open_depth
            && let Some((start, _)) = stack.pop()
            && step + 1 == dec
        {
            if followed_by_paren {
                meta.calls[start] = true;
            } else if let Some(brace_tt) = brace_node {
                meta.struct_closes[idx] = true;
                let non_struct_prev = prev_non_comment_idx(toks, start).is_some_and(|p| {
                    is_non_struct_lit_prev_token(node_text(toks[p], src).trim(), false)
                });
                if !non_struct_prev && is_braced_struct_lit_shape(brace_tt, src) {
                    meta.struct_starts[start] = true;
                }
            }
        }
    }
}

pub(super) fn compute_turbofish_meta(toks: &[Node<'_>], src: &[u8]) -> TurbofishMeta {
    if !toks.iter().any(|n| n.kind() == "::") || !toks.iter().any(|n| n.kind() == "<") {
        return TurbofishMeta::default();
    }
    let mut meta = TurbofishMeta {
        calls: vec![false; toks.len()],
        struct_starts: vec![false; toks.len()],
        struct_closes: vec![false; toks.len()],
    };
    let mut stack: Vec<(usize, usize)> = Vec::new();
    let mut depth = 0usize;
    let mut prev_seg_start: Option<usize> = None;
    let mut i = 0usize;
    while i < toks.len() {
        let kind = toks[i].kind();
        if is_rust_comment_kind(kind) {
            i += 1;
            continue;
        }
        if is_rust_path_seg_kind(kind) {
            if prev_seg_start.is_none() {
                prev_seg_start = Some(i);
            }
            i += 1;
            continue;
        }
        if kind == "::" {
            let after = next_non_comment_idx(toks, i + 1);
            if after < toks.len() && toks[after].kind() == "<" {
                if let Some(start) = prev_seg_start.take() {
                    stack.push((start, depth));
                }
                depth = depth.saturating_add(1);
                i = after + 1;
                continue;
            }
            if after < toks.len() && is_rust_path_seg_kind(toks[after].kind()) {
                i = after;
                continue;
            }
        }
        prev_seg_start = None;
        if kind == "<" && depth > 0 {
            depth = depth.saturating_add(1);
            i += 1;
            continue;
        }
        if matches!(kind, ">" | ">>") {
            close_turbofish_delims(toks, i, src, &mut depth, &mut stack, &mut meta);
        }
        i += 1;
    }
    meta
}

fn is_braced_struct_lit_shape(tt: Node<'_>, src: &[u8]) -> bool {
    let mut cur = tt.walk();
    let mut inner = tt
        .children(&mut cur)
        .filter(|c| !matches!(c.kind(), "{" | "}" | "line_comment" | "block_comment"));
    let Some(t0) = inner.next() else {
        return true;
    };
    if node_text(t0, src).trim() == ".." {
        return true;
    }
    if t0.kind() != "identifier" {
        return false;
    }
    let Some(t1) = inner.next() else {
        return true;
    };
    t1.kind() == "," || (t1.kind() == ":" && inner.next().is_none_or(|t2| t2.kind() != ":"))
}

fn is_non_struct_lit_prev_token(tok: &str, allow_eq: bool) -> bool {
    (!allow_eq && tok == "=")
        || matches!(
            tok,
            "if" | "while"
                | "for"
                | "match"
                | "else"
                | "loop"
                | "in"
                | "!"
                | "=="
                | "!="
                | "&&"
                | "||"
                | ".."
                | "..="
                | "<"
                | ">"
                | "<="
                | ">="
                | "struct"
                | "enum"
                | "union"
                | "trait"
                | "impl"
                | "mod"
                | "where"
        )
}

pub(super) fn is_braced_struct_lit_body(
    toks: &[Node<'_>],
    brace_idx: usize,
    struct_closes: &[bool],
    in_where_clause: bool,
    src: &[u8],
) -> bool {
    let brace_tt = toks[brace_idx];
    if in_where_clause
        || brace_tt.kind() != "token_tree"
        || !is_braced_token_tree(brace_tt)
        || !is_braced_struct_lit_shape(brace_tt, src)
    {
        return false;
    }
    let Some(prev_idx) = prev_non_comment_idx(toks, brace_idx) else {
        return false;
    };
    if struct_closes.get(prev_idx).copied().unwrap_or(false) {
        return true;
    }
    if !is_rust_path_seg_kind(toks[prev_idx].kind()) {
        return false;
    }
    let mut path_start = prev_idx;
    while let Some(colon_idx) = prev_non_comment_idx(toks, path_start)
        && toks[colon_idx].kind() == "::"
        && let Some(seg_idx) = prev_non_comment_idx(toks, colon_idx)
        && is_rust_path_seg_kind(toks[seg_idx].kind())
    {
        path_start = seg_idx;
    }
    prev_non_comment_idx(toks, path_start)
        .is_none_or(|p| !is_non_struct_lit_prev_token(node_text(toks[p], src).trim(), true))
}

fn is_rust_token_struct_lit_after(
    toks: &[Node<'_>],
    tok_start: usize,
    after_end: usize,
    in_where_clause: bool,
    src: &[u8],
) -> bool {
    if in_where_clause {
        return false;
    }
    let Some(&brace_tt) = toks.get(after_end) else {
        return false;
    };
    if brace_tt.kind() != "token_tree"
        || !is_braced_token_tree(brace_tt)
        || !is_braced_struct_lit_shape(brace_tt, src)
    {
        return false;
    }
    prev_non_comment_idx(toks, tok_start)
        .is_none_or(|p| !is_non_struct_lit_prev_token(node_text(toks[p], src).trim(), false))
}

pub(super) fn resolve_token_ns_hint(
    toks: &[Node<'_>],
    tok_start: usize,
    after_end: usize,
    turbofish_depth: usize,
    in_where_clause: bool,
    tf_meta: &TurbofishMeta,
    src: &[u8],
) -> TokenNsHint {
    if tf_meta.calls.get(tok_start).copied().unwrap_or(false) {
        return TokenNsHint::ValueOnly;
    }
    if !in_where_clause
        && tf_meta
            .struct_starts
            .get(tok_start)
            .copied()
            .unwrap_or(false)
    {
        return TokenNsHint::TypeOnly;
    }
    if turbofish_depth > 0 {
        return TokenNsHint::TypeOrConst;
    }
    if is_rust_token_struct_lit_after(toks, tok_start, after_end, in_where_clause, src) {
        return TokenNsHint::TypeOnly;
    }
    TokenNsHint::Any
}

pub(super) fn advance_token_path_start(
    toks: &[Node<'_>],
    i: &mut usize,
    turbofish_depth: &mut usize,
) -> Option<(usize, bool)> {
    let kind = toks[*i].kind();
    if kind == "::" {
        let after = next_non_comment_idx(toks, *i + 1);
        if after < toks.len() && toks[after].kind() == "<" {
            *turbofish_depth = turbofish_depth.saturating_add(1);
            *i = after + 1;
            return None;
        }
        if after < toks.len() && is_rust_path_seg_kind(toks[after].kind()) {
            *i = after;
            return Some((after, true));
        }
        *i += 1;
        return None;
    }
    if kind == "<" && *turbofish_depth > 0 {
        *turbofish_depth = turbofish_depth.saturating_add(1);
        *i += 1;
        return None;
    }
    if is_rust_path_seg_kind(kind) {
        return Some((*i, false));
    }
    *i += 1;
    None
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/treesitter/rust_token_shapes.rs"]
mod tests;
