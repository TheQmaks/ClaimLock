use tree_sitter::Node;

use crate::errors::ClaimLockError;
use crate::extractors::languages::{LanguageId, MAX_AST_DEPTH, node_text, strip_rust_raw_ident};

use super::deps::DepSink;
use super::noise::is_wildcard_builtin_ident;
use super::rust_items::RustNs;
use super::rust_local_shadows::RustLocalShadows;
use super::rust_scopes::RustModScopes;
use super::rust_token_shapes::{
    TokenNsHint, advance_token_path_start, compute_turbofish_meta, is_braced_struct_lit_body,
    is_braced_token_tree, is_rust_comment_kind, is_rust_path_seg_kind, is_rust_token_non_ref_ident,
    next_non_comment_idx, resolve_token_ns_hint,
};

/// Standard prelude built-in `#[derive(...)]` macro names (do not retain globs when unresolved).
const RUST_BUILTIN_DERIVES: &[&str] = &[
    "Clone",
    "Copy",
    "Debug",
    "Default",
    "Eq",
    "Hash",
    "Ord",
    "PartialEq",
    "PartialOrd",
];

#[derive(Clone, Copy)]
pub(super) struct RustAttrCtx<'a> {
    pub(super) src: &'a [u8],
    pub(super) scopes: &'a RustModScopes<'a>,
    pub(super) rust_shadows: Option<&'a RustLocalShadows>,
    pub(super) check_wildcards: bool,
}

/// Walks a Rust `token_tree` node (from regular `macro_invocation`s, custom proc-macro attributes,
/// `#[doc = macro!(...)]`, or `macro_rules!` bodies) resolving `super::`/`crate::`/`self::` and
/// aliased paths while skipping lifetimes, `.field` accesses, and struct-literal field labels.
pub(super) fn walk_rust_token_tree(
    ctx: RustAttrCtx<'_>,
    tt: Node<'_>,
    initial_depth: usize,
    sink: &mut DepSink<'_>,
) -> Result<bool, ClaimLockError> {
    if initial_depth > MAX_AST_DEPTH {
        return Err(sink.ast_depth_error());
    }
    let mut pending = vec![(tt, initial_depth, false)];
    drain_rust_token_trees(ctx, &mut pending, false, sink)
}

/// Walks the token slice after `=` in `#[cfg_attr(..., doc = ...)]` or `#[cfg_attr(..., a = ...)]`.
pub(super) fn walk_cfg_attr_value_tokens<'tree>(
    ctx: RustAttrCtx<'_>,
    initial: &[Node<'tree>],
    initial_depth: usize,
    sink: &mut DepSink<'_>,
) -> Result<bool, ClaimLockError> {
    if initial_depth > MAX_AST_DEPTH {
        return Err(sink.ast_depth_error());
    }
    let mut pending: Vec<(Node<'tree>, usize, bool)> = Vec::new();
    let saw_unresolved =
        scan_rust_token_slice(ctx, initial, initial_depth, false, sink, &mut pending)?;
    drain_rust_token_trees(ctx, &mut pending, saw_unresolved, sink)
}

fn drain_rust_token_trees<'tree>(
    ctx: RustAttrCtx<'_>,
    pending: &mut Vec<(Node<'tree>, usize, bool)>,
    mut saw_unresolved: bool,
    sink: &mut DepSink<'_>,
) -> Result<bool, ClaimLockError> {
    let mut buf: Vec<Node<'tree>> = Vec::new();
    while let Some((tt, cur_depth, in_struct_lit_braces)) = pending.pop() {
        if ctx.scopes.has_limit_error() {
            return Ok(saw_unresolved);
        }
        if cur_depth > MAX_AST_DEPTH {
            return Err(sink.ast_depth_error());
        }
        buf.clear();
        let mut cur = tt.walk();
        for child in tt.children(&mut cur) {
            if !matches!(
                child.kind(),
                "(" | ")" | "[" | "]" | "{" | "}" | "line_comment" | "block_comment"
            ) {
                buf.push(child);
            }
        }
        if !buf.is_empty() && cur_depth >= MAX_AST_DEPTH {
            return Err(sink.ast_depth_error());
        }
        saw_unresolved |=
            scan_rust_token_slice(ctx, &buf, cur_depth, in_struct_lit_braces, sink, pending)?;
    }
    Ok(saw_unresolved)
}

fn collect_rust_token_path<'a>(
    toks: &[Node<'_>],
    mut i: usize,
    src: &'a [u8],
    segs: &mut Vec<&'a str>,
) -> usize {
    segs.clear();
    loop {
        let text = strip_rust_raw_ident(node_text(toks[i], src).trim());
        if !text.is_empty() {
            segs.push(text);
        }
        i = next_non_comment_idx(toks, i + 1);
        if i < toks.len() && toks[i].kind() == "::" {
            let next_seg = next_non_comment_idx(toks, i + 1);
            if next_seg < toks.len() && is_rust_path_seg_kind(toks[next_seg].kind()) {
                i = next_seg;
                continue;
            }
        }
        return i;
    }
}

fn emit_rust_token_macro_call<'tree>(
    ctx: RustAttrCtx<'_>,
    segs: &[&str],
    has_leading_colons: bool,
    tok: Node<'tree>,
    cur_depth: usize,
    sink: &mut DepSink<'_>,
    pending: &mut Vec<(Node<'tree>, usize, bool)>,
) -> Result<bool, ClaimLockError> {
    for call_target in resolve_macro_call_targets(ctx, segs, has_leading_colons) {
        sink.insert(format!("call:{call_target}"))?;
    }
    let unresolved =
        resolve_rust_token_path(ctx, segs, has_leading_colons, RustNs::Macro, false, sink)?;
    pending.push((tok, cur_depth + 1, false));
    Ok(unresolved)
}

struct TokenSliceState {
    turbofish_depth: usize,
    in_where_clause: bool,
    in_ctrl_header: bool,
    i: usize,
}

fn step_non_path_token<'tree>(
    toks: &[Node<'tree>],
    cur_depth: usize,
    src: &[u8],
    struct_closes: &[bool],
    state: &mut TokenSliceState,
    pending: &mut Vec<(Node<'tree>, usize, bool)>,
) -> bool {
    let kind = toks[state.i].kind();
    if is_rust_comment_kind(kind) {
        state.i += 1;
        return true;
    }
    if matches!(kind, ">" | ">>") {
        let dec = if kind == ">>" {
            state.turbofish_depth.min(2)
        } else {
            1
        };
        state.turbofish_depth = state.turbofish_depth.saturating_sub(dec);
        state.i += 1;
        return true;
    }
    if matches!(kind, "token_tree" | "token_repetition") {
        let suppress_struct_lit = state.in_where_clause || state.in_ctrl_header;
        let child_is_struct_lit = kind == "token_tree"
            && is_braced_struct_lit_body(toks, state.i, struct_closes, suppress_struct_lit, src);
        if kind == "token_tree" && is_braced_token_tree(toks[state.i]) {
            state.in_where_clause = false;
            state.in_ctrl_header = false;
        }
        pending.push((toks[state.i], cur_depth + 1, child_is_struct_lit));
        state.i += 1;
        return true;
    }
    if kind == ";" {
        state.in_where_clause = false;
        state.in_ctrl_header = false;
        state.i += 1;
        return true;
    }
    if kind == "=>" {
        state.in_ctrl_header = false;
        state.i += 1;
        return true;
    }
    if kind == "where" || node_text(toks[state.i], src).trim() == "where" {
        state.in_where_clause = true;
        state.i += 1;
        return true;
    }
    if matches!(kind, "if" | "while" | "for" | "match") {
        state.in_ctrl_header = true;
        state.i += 1;
        return true;
    }
    false
}

fn scan_rust_token_slice<'tree>(
    ctx: RustAttrCtx<'_>,
    toks: &[Node<'tree>],
    cur_depth: usize,
    in_struct_lit_braces: bool,
    sink: &mut DepSink<'_>,
    pending: &mut Vec<(Node<'tree>, usize, bool)>,
) -> Result<bool, ClaimLockError> {
    sink.charge_visits(toks.len().max(1))?;
    let mut saw_unresolved = false;
    let mut segs: Vec<&str> = Vec::new();
    let tf_meta = compute_turbofish_meta(toks, ctx.src);
    let mut state = TokenSliceState {
        turbofish_depth: 0,
        in_where_clause: false,
        in_ctrl_header: false,
        i: 0,
    };
    while state.i < toks.len() {
        if ctx.scopes.has_limit_error() {
            return Ok(saw_unresolved);
        }
        if step_non_path_token(
            toks,
            cur_depth,
            ctx.src,
            &tf_meta.struct_closes,
            &mut state,
            pending,
        ) {
            continue;
        }
        let Some((tok_start, has_leading_colons)) =
            advance_token_path_start(toks, &mut state.i, &mut state.turbofish_depth)
        else {
            continue;
        };
        state.i = collect_rust_token_path(toks, tok_start, ctx.src, &mut segs);
        let skip_non_ref = segs.is_empty()
            || (!has_leading_colons
                && segs.len() == 1
                && toks[tok_start].kind() == "identifier"
                && is_rust_token_non_ref_ident(
                    toks,
                    tok_start,
                    state.i,
                    in_struct_lit_braces && !state.in_where_clause,
                ));
        if skip_non_ref {
            continue;
        }
        if state.i < toks.len()
            && toks[state.i].kind() == "!"
            && let Some(after_bang) = Some(next_non_comment_idx(toks, state.i + 1))
                .filter(|&idx| idx < toks.len() && toks[idx].kind() == "token_tree")
        {
            saw_unresolved |= emit_rust_token_macro_call(
                ctx,
                &segs,
                has_leading_colons,
                toks[after_bang],
                cur_depth,
                sink,
                pending,
            )?;
            state.i = after_bang + 1;
            continue;
        }
        let hint = resolve_token_ns_hint(
            toks,
            tok_start,
            state.i,
            state.turbofish_depth,
            state.in_where_clause || state.in_ctrl_header,
            &tf_meta,
            ctx.src,
        );
        saw_unresolved |=
            resolve_rust_token_value_or_type(ctx, &segs, has_leading_colons, hint, sink)?;
    }
    Ok(saw_unresolved)
}

fn resolve_macro_call_targets(
    ctx: RustAttrCtx<'_>,
    segs: &[&str],
    has_leading_colons: bool,
) -> Vec<String> {
    if has_leading_colons {
        return vec![format!("::{}!", segs.join("::"))];
    }
    if segs.len() == 1 {
        let name = segs[0];
        if let Some(canons) =
            ctx.scopes
                .resolve_ident_calls_filtered(name, RustNs::Macro, ctx.rust_shadows)
            && !canons.is_empty()
        {
            return canons.into_iter().map(|c| format!("{c}!")).collect();
        }
        return vec![format!("{name}!")];
    }
    let head = segs[0];
    let resolved = if matches!(head, "super" | "crate" | "self") {
        ctx.scopes
            .resolve_scoped_calls_filtered(segs, RustNs::Macro, None)
    } else {
        ctx.scopes
            .resolve_scoped_calls_filtered(segs, RustNs::Macro, ctx.rust_shadows)
    };
    if !resolved.is_empty() {
        return resolved.into_iter().map(|r| format!("{r}!")).collect();
    }
    vec![format!("{}!", segs.join("::"))]
}

fn emit_imports(
    canons: impl IntoIterator<Item = impl AsRef<str>>,
    sink: &mut DepSink<'_>,
) -> Result<(), ClaimLockError> {
    for canon in canons {
        sink.insert(format!("import:{}", canon.as_ref()))?;
    }
    Ok(())
}

fn resolve_single_token_ns(
    ctx: RustAttrCtx<'_>,
    name: &str,
    ns: RustNs,
    allow_const: bool,
    sink: &mut DepSink<'_>,
) -> Result<bool, ClaimLockError> {
    let is_known_local = |ns: RustNs, ac: bool| {
        ctx.rust_shadows
            .is_some_and(|s| s.has_any_ns_shadow(name, ns, ac))
            || ctx.scopes.has_local_item_ex(name, ns, ac)
    };
    if let Some(canons) = ctx
        .scopes
        .resolve_ident_all_filtered(name, ns, false, ctx.rust_shadows)
    {
        emit_imports(canons, sink)?;
        return Ok(false);
    }
    if allow_const
        && !is_known_local(ns, false)
        && let Some(canons) =
            ctx.scopes
                .resolve_ident_all_filtered(name, ns, true, ctx.rust_shadows)
    {
        emit_imports(canons, sink)?;
        return Ok(false);
    }
    Ok(ctx.check_wildcards
        && !is_known_local(ns, allow_const)
        && !is_wildcard_builtin_ident(LanguageId::Rust, name))
}

fn resolve_single_token_ident(
    ctx: RustAttrCtx<'_>,
    name: &str,
    hint: TokenNsHint,
    sink: &mut DepSink<'_>,
) -> Result<bool, ClaimLockError> {
    if name == "_" {
        return Ok(false);
    }
    match hint {
        TokenNsHint::ValueOnly => resolve_single_token_ns(ctx, name, RustNs::Value, false, sink),
        TokenNsHint::TypeOnly => resolve_single_token_ns(ctx, name, RustNs::Type, false, sink),
        TokenNsHint::TypeOrConst => resolve_single_token_ns(ctx, name, RustNs::Type, true, sink),
        TokenNsHint::Any => {
            let val_hit =
                ctx.scopes
                    .resolve_ident_all_filtered(name, RustNs::Value, false, ctx.rust_shadows);
            let ty_hit =
                ctx.scopes
                    .resolve_ident_all_filtered(name, RustNs::Type, false, ctx.rust_shadows);
            let (val_resolved, ty_resolved) = (val_hit.is_some(), ty_hit.is_some());
            for canons in [val_hit, ty_hit].into_iter().flatten() {
                emit_imports(canons, sink)?;
            }
            let is_known_local = |ns: RustNs, allow_const: bool| {
                ctx.rust_shadows
                    .is_some_and(|s| s.has_any_ns_shadow(name, ns, allow_const))
                    || ctx.scopes.has_local_item_ex(name, ns, allow_const)
            };
            let val_done = val_resolved || is_known_local(RustNs::Value, false);
            let ty_done = ty_resolved || is_known_local(RustNs::Type, true);
            Ok(ctx.check_wildcards
                && !(val_done && ty_done)
                && !is_wildcard_builtin_ident(LanguageId::Rust, name))
        }
    }
}

fn resolve_rust_token_value_or_type(
    ctx: RustAttrCtx<'_>,
    segs: &[&str],
    has_leading_colons: bool,
    hint: TokenNsHint,
    sink: &mut DepSink<'_>,
) -> Result<bool, ClaimLockError> {
    if has_leading_colons || segs.is_empty() {
        return Ok(false);
    }
    if segs.len() == 1 {
        return resolve_single_token_ident(ctx, segs[0], hint, sink);
    }
    let head = segs[0];
    if matches!(head, "super" | "crate" | "self") {
        emit_imports(ctx.scopes.resolve_scoped_all(segs, RustNs::Value), sink)?;
        emit_imports(ctx.scopes.resolve_scoped_all(segs, RustNs::Type), sink)?;
        return Ok(false);
    }
    if let Some((_, imp_depth)) = ctx.scopes.resolve_relative_frame_alias(head) {
        if !ctx
            .rust_shadows
            .is_some_and(|s| s.is_type_shadowed(head, imp_depth))
        {
            emit_imports(
                ctx.scopes
                    .resolve_scoped_imported_targets(segs, RustNs::Value),
                sink,
            )?;
            emit_imports(
                ctx.scopes
                    .resolve_scoped_imported_targets(segs, RustNs::Type),
                sink,
            )?;
            if let Some(canons) =
                ctx.scopes
                    .resolve_ident_all_filtered(head, RustNs::Type, false, ctx.rust_shadows)
            {
                emit_imports(canons, sink)?;
            }
        }
        return Ok(false);
    }
    resolve_rust_token_path(ctx, segs, has_leading_colons, RustNs::Value, false, sink)
}

pub(super) fn resolve_rust_token_path(
    ctx: RustAttrCtx<'_>,
    segs: &[&str],
    has_leading_colons: bool,
    ns: RustNs,
    is_derive: bool,
    sink: &mut DepSink<'_>,
) -> Result<bool, ClaimLockError> {
    if has_leading_colons || segs.is_empty() {
        return Ok(false);
    }
    if segs.len() == 1 {
        let name = segs[0];
        if name == "_" {
            return Ok(false);
        }
        if let Some(canons) =
            ctx.scopes
                .resolve_ident_all_filtered(name, ns, false, ctx.rust_shadows)
        {
            emit_imports(canons, sink)?;
            return Ok(false);
        }
        let is_builtin = is_derive && RUST_BUILTIN_DERIVES.contains(&name);
        return Ok(ctx.check_wildcards
            && !is_builtin
            && !ctx
                .rust_shadows
                .is_some_and(|s| s.has_any_ns_shadow(name, ns, false))
            && !ctx.scopes.has_local_item(name, ns)
            && !is_wildcard_builtin_ident(LanguageId::Rust, name));
    }
    let head = segs[0];
    if matches!(head, "super" | "crate" | "self") {
        emit_imports(ctx.scopes.resolve_scoped_all(segs, ns), sink)?;
        return Ok(false);
    }
    if let Some((_, imp_depth)) = ctx.scopes.resolve_relative_frame_alias(head) {
        if !ctx
            .rust_shadows
            .is_some_and(|s| s.is_type_shadowed(head, imp_depth))
        {
            emit_imports(ctx.scopes.resolve_scoped_imported_targets(segs, ns), sink)?;
            if let Some(canons) =
                ctx.scopes
                    .resolve_ident_all_filtered(head, RustNs::Type, false, ctx.rust_shadows)
            {
                emit_imports(canons, sink)?;
            }
        }
        return Ok(false);
    }
    if let Some(canons) =
        ctx.scopes
            .resolve_ident_all_filtered(head, RustNs::Type, false, ctx.rust_shadows)
    {
        emit_imports(canons, sink)?;
        return Ok(false);
    }
    Ok(ctx.check_wildcards
        && !ctx
            .rust_shadows
            .is_some_and(|s| s.has_any_type_shadow(head))
        && !ctx.scopes.has_local_item(head, RustNs::Type)
        && !is_wildcard_builtin_ident(LanguageId::Rust, head))
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/treesitter/rust_tokens.rs"]
mod tests;
