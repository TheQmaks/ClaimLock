use tree_sitter::Node;

use crate::errors::ClaimLockError;
use crate::extractors::languages::{MAX_AST_DEPTH, node_text, strip_rust_raw_ident};

use super::callees::collect_rust_scoped_segments;
use super::deps::{DepSink, DepWalkEvent};
use super::rust_items::RustNs;
pub(super) use super::rust_tokens::{
    RustAttrCtx, resolve_rust_token_path, walk_cfg_attr_value_tokens,
};

/// Standard rustc built-in attribute names whose identifier and non-macro metadata arguments
/// must never be resolved as Rust imports or trigger glob retention.
const RUST_BUILTIN_ATTRIBUTES: &[&str] = &[
    "align",
    "allow",
    "automatically_derived",
    "bench",
    "cfg",
    "cfg_attr",
    "cold",
    "collapse_debuginfo",
    "crate_name",
    "crate_type",
    "debugger_visualizer",
    "deny",
    "deprecated",
    "derive",
    "diagnostic",
    "doc",
    "expect",
    "export_name",
    "feature",
    "forbid",
    "global_allocator",
    "ignore",
    "inline",
    "instruction_set",
    "link",
    "link_name",
    "link_ordinal",
    "link_section",
    "macro_export",
    "macro_use",
    "must_use",
    "naked",
    "no_builtins",
    "no_core",
    "no_implicit_prelude",
    "no_link",
    "no_main",
    "no_mangle",
    "no_std",
    "non_exhaustive",
    "optimize",
    "panic_handler",
    "path",
    "proc_macro",
    "proc_macro_attribute",
    "proc_macro_derive",
    "recursion_limit",
    "repr",
    "should_panic",
    "target_feature",
    "test",
    "track_caller",
    "type_length_limit",
    "used",
    "warn",
    "windows_subsystem",
];

/// Built-in rustc tool/diagnostic attribute prefixes (e.g. `#[rustfmt::skip]`,
/// `#[diagnostic::on_unimplemented(...)]`, `#[clippy::...]`).
const RUST_BUILTIN_TOOL_NS: &[&str] = &["clippy", "diagnostic", "rustfmt"];

/// Prelude/non-reserved built-in attribute names that `rustc` allows explicit `use pm::<attr>;`
/// proc-macro attribute imports to shadow. (`derive` stays excluded to preserve built-in derive
/// tests where `named::derive` is intentionally ignored.)
const RUST_SHADOWABLE_BUILTIN_ATTRIBUTES: &[&str] =
    &["align", "bench", "diagnostic", "global_allocator", "test"];

pub(super) fn is_rust_builtin_attribute(name: &str) -> bool {
    RUST_BUILTIN_ATTRIBUTES.contains(&strip_rust_raw_ident(name))
}

fn is_shadowed_builtin_attr(ctx: RustAttrCtx<'_>, name: &str) -> bool {
    RUST_SHADOWABLE_BUILTIN_ATTRIBUTES.contains(&strip_rust_raw_ident(name))
        && ctx
            .scopes
            .resolve_ident_all_filtered(name, RustNs::Macro, false, ctx.rust_shadows)
            .is_some_and(|targets| !targets.is_empty())
}

fn is_rust_attr_node_with_parent(node: Node<'_>, parent: Option<Node<'_>>) -> bool {
    node.kind() == "attribute"
        && parent.is_some_and(|p| matches!(p.kind(), "attribute_item" | "inner_attribute_item"))
}

fn is_rust_attr_node(node: Node<'_>) -> bool {
    is_rust_attr_node_with_parent(node, node.parent())
}

fn first_non_comment_named_child(node: Node<'_>) -> Option<Node<'_>> {
    let mut cur = node.walk();
    node.named_children(&mut cur)
        .find(|c| !matches!(c.kind(), "line_comment" | "block_comment"))
}

/// Returns `true` when `node` is the path head of a Rust `attribute` (`#[my_attr]`,
/// `#![my_attr]`, or `#[super::my_attr]`), which lives in `RustNs::Macro`.
pub(super) fn is_rust_attribute_path_with_ancestors(
    node: Node<'_>,
    parent: Option<Node<'_>>,
    grandparent: Option<Node<'_>>,
) -> bool {
    let Some(p) = parent else {
        return false;
    };
    is_rust_attr_node_with_parent(p, grandparent)
        && first_non_comment_named_child(p).is_some_and(|f| f.id() == node.id())
}

pub(super) fn is_rust_attribute_path(node: Node<'_>) -> bool {
    let parent = node.parent();
    let grandparent = parent.and_then(|p| p.parent());
    is_rust_attribute_path_with_ancestors(node, parent, grandparent)
}

/// Handles a Rust `attribute` or `token_tree` node during dependency walking.
pub(super) fn handle_rust_attr_or_token_node<'tree>(
    ctx: RustAttrCtx<'_>,
    node: Node<'tree>,
    depth: usize,
    sink: &mut DepSink<'_>,
    stack: &mut Vec<DepWalkEvent<'tree>>,
) -> Result<Option<bool>, ClaimLockError> {
    match node.kind() {
        "attribute" => handle_rust_attribute_node(ctx, node, depth, sink, stack),
        "token_tree" => super::rust_tokens::walk_rust_token_tree(ctx, node, depth, sink).map(Some),
        _ => Ok(None),
    }
}

/// Handles a Rust `attribute` node (`#[...]` or `#![...]`).
///
/// Returns `Ok(Some(saw_unresolved))` when the attribute was fully handled (caller must NOT walk
/// its children generically), or `Ok(None)` for custom proc-macro attributes whose path and
/// token-tree arguments should proceed through normal dependency walking.
pub(super) fn handle_rust_attribute_node<'tree>(
    ctx: RustAttrCtx<'_>,
    node: Node<'tree>,
    depth: usize,
    sink: &mut DepSink<'_>,
    stack: &mut Vec<DepWalkEvent<'tree>>,
) -> Result<Option<bool>, ClaimLockError> {
    if !is_rust_attr_node(node) {
        return Ok(None);
    }
    let Some(path_node) = first_non_comment_named_child(node) else {
        return Ok(Some(false));
    };
    // Rust 2024 built-in `#[unsafe(no_mangle)]` / `#[unsafe(export_name = "...")]` / `#[unsafe(naked)]`:
    // `unsafe` is a reserved keyword (never a proc-macro attribute; raw `r#unsafe` is excluded).
    if path_node.kind() == "unsafe"
        || (path_node.kind() == "identifier" && node_text(path_node, ctx.src).trim() == "unsafe")
    {
        return Ok(Some(false));
    }
    if path_node.kind() == "identifier" {
        let name = strip_rust_raw_ident(node_text(path_node, ctx.src).trim());
        if !is_rust_builtin_attribute(name) || is_shadowed_builtin_attr(ctx, name) {
            return Ok(None);
        }
        let args = node.child_by_field_name("arguments");
        if name == "derive" {
            let saw_unresolved = match args {
                Some(tt) => resolve_derive_token_tree(ctx, tt, sink)?,
                None => false,
            };
            return Ok(Some(saw_unresolved));
        }
        if name == "cfg_attr" {
            let saw_unresolved = match args {
                Some(tt) => resolve_cfg_attr_token_tree(ctx, tt, depth, 0, sink, stack)?,
                None => false,
            };
            return Ok(Some(saw_unresolved));
        }
        // Built-in attributes (`#[inline]`, `#[allow(...)]`, `#[cfg(...)]`, `#[repr(...)]`,
        // `#[doc = ...]`, etc.): skip name and metadata `arguments`, but still walk `= value`
        // expressions (e.g. `#[doc = include_str!(...)]` or `#[doc = MY_CONST]`).
        if let Some(val) = node.child_by_field_name("value") {
            stack.push(DepWalkEvent::Enter(val, depth + 1));
        }
        return Ok(Some(false));
    }
    if path_node.kind() == "scoped_identifier"
        && let Some((segs, has_leading)) = collect_rust_scoped_segments(path_node, ctx.src)
        && !has_leading
        && segs
            .first()
            .is_some_and(|&head| is_unimported_tool_attr_ns(ctx, head))
    {
        return Ok(Some(false));
    }
    Ok(None)
}

fn is_unimported_tool_attr_ns(ctx: RustAttrCtx<'_>, head: &str) -> bool {
    if !RUST_BUILTIN_TOOL_NS.contains(&head) {
        return false;
    }
    ctx.scopes
        .resolve_ident_first_filtered(head, RustNs::Type, ctx.rust_shadows)
        .is_none()
}

fn resolve_derive_token_tree(
    ctx: RustAttrCtx<'_>,
    tt: Node<'_>,
    sink: &mut DepSink<'_>,
) -> Result<bool, ClaimLockError> {
    let mut saw_unresolved = false;
    let mut segs: Vec<&str> = Vec::new();
    let mut has_leading_colons = false;
    let mut cur = tt.walk();
    for child in tt.children(&mut cur) {
        let kind = child.kind();
        if matches!(
            kind,
            "(" | ")" | "[" | "]" | "{" | "}" | "line_comment" | "block_comment"
        ) {
            continue;
        }
        if kind == "," {
            if !segs.is_empty() {
                saw_unresolved |= resolve_rust_token_path(
                    ctx,
                    &segs,
                    has_leading_colons,
                    RustNs::Macro,
                    true,
                    sink,
                )?;
                segs.clear();
                has_leading_colons = false;
            }
            continue;
        }
        if kind == "::" {
            if segs.is_empty() {
                has_leading_colons = true;
            }
            continue;
        }
        if matches!(kind, "identifier" | "crate" | "self" | "super") {
            let text = strip_rust_raw_ident(node_text(child, ctx.src).trim());
            if !text.is_empty() {
                segs.push(text);
            }
        }
    }
    if !segs.is_empty() {
        saw_unresolved |=
            resolve_rust_token_path(ctx, &segs, has_leading_colons, RustNs::Macro, true, sink)?;
    }
    Ok(saw_unresolved)
}

fn resolve_cfg_attr_token_tree<'tree>(
    ctx: RustAttrCtx<'_>,
    tt: Node<'tree>,
    ast_depth: usize,
    rec_depth: usize,
    sink: &mut DepSink<'_>,
    stack: &mut Vec<DepWalkEvent<'tree>>,
) -> Result<bool, ClaimLockError> {
    if rec_depth >= MAX_AST_DEPTH || ast_depth.saturating_add(rec_depth) >= MAX_AST_DEPTH {
        return Err(sink.ast_depth_error());
    }
    sink.charge_visits(1)?;
    let mut saw_unresolved = false;
    let mut past_predicate = false;
    let mut item_tokens: Vec<Node<'tree>> = Vec::new();
    let mut cur = tt.walk();
    for child in tt.children(&mut cur) {
        let kind = child.kind();
        if matches!(
            kind,
            "(" | ")" | "[" | "]" | "{" | "}" | "line_comment" | "block_comment"
        ) {
            continue;
        }
        if kind == "," {
            if !past_predicate {
                past_predicate = true;
            } else if !item_tokens.is_empty() {
                saw_unresolved |=
                    process_cfg_attr_item(ctx, &item_tokens, ast_depth, rec_depth, sink, stack)?;
                item_tokens.clear();
            }
            continue;
        }
        if past_predicate {
            item_tokens.push(child);
        }
    }
    if past_predicate && !item_tokens.is_empty() {
        saw_unresolved |=
            process_cfg_attr_item(ctx, &item_tokens, ast_depth, rec_depth, sink, stack)?;
    }
    Ok(saw_unresolved)
}

fn process_cfg_attr_item<'tree>(
    ctx: RustAttrCtx<'_>,
    tokens: &[Node<'tree>],
    ast_depth: usize,
    rec_depth: usize,
    sink: &mut DepSink<'_>,
    stack: &mut Vec<DepWalkEvent<'tree>>,
) -> Result<bool, ClaimLockError> {
    if tokens.first().is_some_and(|tok| {
        tok.kind() == "unsafe"
            || (tok.kind() == "identifier" && node_text(*tok, ctx.src).trim() == "unsafe")
    }) {
        return Ok(false);
    }
    let mut segs: Vec<&str> = Vec::new();
    let mut has_leading_colons = false;
    let mut idx = 0usize;
    while idx < tokens.len() {
        let tok = tokens[idx];
        match tok.kind() {
            "::" => {
                if segs.is_empty() {
                    has_leading_colons = true;
                }
            }
            "identifier" | "crate" | "self" | "super" => {
                let text = strip_rust_raw_ident(node_text(tok, ctx.src).trim());
                if !text.is_empty() {
                    segs.push(text);
                }
            }
            _ => break,
        }
        idx += 1;
    }
    if segs.is_empty() {
        return Ok(false);
    }
    let rest = &tokens[idx..];
    let value_depth = ast_depth.saturating_add(rec_depth).saturating_add(1);
    if value_depth > MAX_AST_DEPTH {
        return Err(sink.ast_depth_error());
    }
    if segs.len() == 1
        && !has_leading_colons
        && is_rust_builtin_attribute(segs[0])
        && !is_shadowed_builtin_attr(ctx, segs[0])
    {
        if segs[0] == "derive"
            && let Some(&tt) = rest.first()
            && tt.kind() == "token_tree"
        {
            return resolve_derive_token_tree(ctx, tt, sink);
        }
        if segs[0] == "cfg_attr"
            && let Some(&tt) = rest.first()
            && tt.kind() == "token_tree"
        {
            return resolve_cfg_attr_token_tree(ctx, tt, ast_depth, rec_depth + 1, sink, stack);
        }
        if rest.first().is_some_and(|tok| tok.kind() == "=") {
            return walk_cfg_attr_value_tokens(ctx, &rest[1..], value_depth, sink);
        }
        return Ok(false);
    }
    if segs.len() > 1 && !has_leading_colons && is_unimported_tool_attr_ns(ctx, segs[0]) {
        return Ok(false);
    }
    let mut saw_unresolved =
        resolve_rust_token_path(ctx, &segs, has_leading_colons, RustNs::Macro, false, sink)?;
    if rest.first().is_some_and(|tok| tok.kind() == "=") {
        saw_unresolved |= walk_cfg_attr_value_tokens(ctx, &rest[1..], value_depth, sink)?;
    } else {
        for &tok in rest.iter().rev() {
            if tok.kind() == "token_tree" {
                stack.push(DepWalkEvent::Enter(tok, value_depth));
            }
        }
    }
    Ok(saw_unresolved)
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/treesitter/rust_attrs.rs"]
mod tests;
