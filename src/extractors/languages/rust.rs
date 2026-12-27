use std::borrow::Cow;
use std::sync::Arc;

use tree_sitter::Node;

#[cfg(test)]
use super::rust_imports::collect_rust_fn_body_imports;
use super::{
    CachedSymbolIndex, CachedSymbolMatch, MAX_AST_DEPTH, MAX_SYMBOL_NESTING_DEPTH, NodeLocator,
    SymbolScopeId, cache_nodes, empty_locators, node_text,
};
#[cfg(test)]
use super::{MAX_IMPORT_BYTES, MAX_IMPORT_EXPANSIONS};

#[cfg(test)]
const MAX_RUST_USE_EXPANSIONS: usize = MAX_IMPORT_EXPANSIONS;
#[cfg(test)]
const MAX_RUST_USE_BYTES: usize = MAX_IMPORT_BYTES;

pub(super) fn index(root: Node<'_>, src: &[u8], index: &mut CachedSymbolIndex) {
    let mut worklist: Vec<(Node<'_>, SymbolScopeId, usize)> = vec![(root, SymbolScopeId::ROOT, 0)];
    while let Some((parent, scope, depth)) = worklist.pop() {
        let mut pending_attrs: Vec<Node<'_>> = Vec::new();
        let mut nested_mods: Vec<(Node<'_>, SymbolScopeId, usize)> = Vec::new();
        let mut cursor = parent.walk();
        for child in parent.children(&mut cursor) {
            index_top_level_child(
                child,
                src,
                scope,
                depth,
                &mut pending_attrs,
                &mut nested_mods,
                index,
            );
        }
        for item in nested_mods.into_iter().rev() {
            worklist.push(item);
        }
    }
}

fn index_top_level_child<'tree>(
    child: Node<'tree>,
    src: &[u8],
    scope: SymbolScopeId,
    depth: usize,
    pending_attrs: &mut Vec<Node<'tree>>,
    nested_mods: &mut Vec<(Node<'tree>, SymbolScopeId, usize)>,
    index: &mut CachedSymbolIndex,
) {
    match child.kind() {
        "attribute_item" => pending_attrs.push(child),
        "line_comment" | "block_comment" => {}
        "function_item" | "struct_item" | "enum_item" | "union_item" | "type_item"
        | "const_item" | "static_item" => {
            let attrs = std::mem::take(pending_attrs);
            let value_field = match child.kind() {
                "type_item" => Some("type"),
                "const_item" | "static_item" => Some("value"),
                _ => None,
            };
            if let Some(name) = child.child_by_field_name("name") {
                index.push(
                    scope,
                    node_text(name, src),
                    CachedSymbolMatch::with_prefix(
                        child,
                        &attrs,
                        value_field.and_then(|field| child.child_by_field_name(field)),
                    ),
                );
            }
        }
        "trait_item" => {
            let attrs = std::mem::take(pending_attrs);
            if let Some(name_node) = child.child_by_field_name("name") {
                let name = node_text(name_node, src);
                if !name.is_empty() {
                    let s = index.enter(scope, name);
                    index.push_at(s, CachedSymbolMatch::with_prefix(child, &attrs, None));
                    if let Some(body) = child.child_by_field_name("body") {
                        index_member_body(body, src, s, &empty_locators(), index);
                    }
                }
            }
        }
        "mod_item" => {
            let attrs = std::mem::take(pending_attrs);
            if let (Some(name_node), Some(body)) = (
                child.child_by_field_name("name"),
                child.child_by_field_name("body"),
            ) {
                let name = node_text(name_node, src);
                if !name.is_empty() {
                    let mod_scope = index.enter(scope, name);
                    index.push_at(
                        mod_scope,
                        CachedSymbolMatch::with_prefix(child, &attrs, None),
                    );
                    if depth < MAX_SYMBOL_NESTING_DEPTH {
                        nested_mods.push((body, mod_scope, depth + 1));
                    }
                }
            }
        }
        "impl_item" => {
            let attrs = std::mem::take(pending_attrs);
            index_impl(child, src, scope, &attrs, index);
        }
        _ => {
            if child.is_named() {
                pending_attrs.clear();
            }
        }
    }
}

fn index_impl(
    impl_node: Node<'_>,
    src: &[u8],
    mod_scope: SymbolScopeId,
    outer_attrs: &[Node<'_>],
    index: &mut CachedSymbolIndex,
) {
    let Some(target_type_node) = impl_node.child_by_field_name("type") else {
        return;
    };
    let Some(type_name) = extract_base_type_name(target_type_node, src) else {
        return;
    };
    let Some(body) = impl_node.child_by_field_name("body") else {
        return;
    };
    let impl_scope = match impl_node.child_by_field_name("trait") {
        Some(trait_node) => {
            let trait_name = extract_base_type_name(trait_node, src)
                .unwrap_or_else(|| compact_rust_type_text(trait_node, src));
            index.enter(mod_scope, &format!("{type_name}::{trait_name}"))
        }
        None => index.enter(mod_scope, type_name.as_ref()),
    };
    let cached_outer = cache_nodes(outer_attrs);
    index_member_body(body, src, impl_scope, &cached_outer, index);
}

fn index_member_body(
    body: Node<'_>,
    src: &[u8],
    scope: SymbolScopeId,
    outer_attrs: &Arc<[NodeLocator]>,
    index: &mut CachedSymbolIndex,
) {
    let mut pending_attrs: Vec<Node<'_>> = Vec::new();
    let mut bcur = body.walk();
    for item in body.children(&mut bcur) {
        match item.kind() {
            "attribute_item" => {
                pending_attrs.push(item);
                continue;
            }
            "line_comment" | "block_comment" => continue,
            _ => {}
        }
        let attrs = std::mem::take(&mut pending_attrs);
        let Some(name) = item.child_by_field_name("name") else {
            continue;
        };
        let value_node = match item.kind() {
            "function_item" | "function_signature_item" | "associated_type" => None,
            "const_item" => item.child_by_field_name("value"),
            "type_item" => item.child_by_field_name("type"),
            _ => continue,
        };
        index.push(
            scope,
            node_text(name, src),
            CachedSymbolMatch::with_prefix(item, &attrs, value_node)
                .with_outer_prefix(Arc::clone(outer_attrs)),
        );
    }
}

fn compact_rust_type_text<'a>(node: Node<'_>, src: &'a [u8]) -> Cow<'a, str> {
    let trimmed = node_text(node, src).trim();
    if trimmed.chars().any(char::is_whitespace) {
        Cow::Owned(trimmed.chars().filter(|c| !c.is_whitespace()).collect())
    } else {
        Cow::Borrowed(trimmed)
    }
}

fn first_rust_bounded_type_target(node: Node<'_>) -> Option<Node<'_>> {
    let mut cur = node.walk();
    node.named_children(&mut cur).find(|c| {
        !matches!(
            c.kind(),
            "lifetime" | "use_bounds" | "line_comment" | "block_comment"
        )
    })
}

fn extract_base_type_name<'a>(mut node: Node<'_>, src: &'a [u8]) -> Option<Cow<'a, str>> {
    let mut depth = 0usize;
    loop {
        if depth >= MAX_AST_DEPTH {
            return None;
        }
        depth += 1;
        match node.kind() {
            "type_identifier" | "identifier" | "primitive_type" => {
                let text = node_text(node, src).trim();
                return (!text.is_empty()).then_some(Cow::Borrowed(text));
            }
            "generic_type" | "reference_type" | "pointer_type" | "higher_ranked_trait_bound" => {
                node = node.child_by_field_name("type")?;
            }
            "scoped_type_identifier" | "scoped_identifier" => {
                node = node.child_by_field_name("name")?;
            }
            "dynamic_type" | "abstract_type" => {
                node = node.child_by_field_name("trait")?;
            }
            "parenthesized_type" => {
                let mut cur = node.walk();
                node = node
                    .named_children(&mut cur)
                    .find(|c| !matches!(c.kind(), "line_comment" | "block_comment"))?;
            }
            "bounded_type" => {
                node = first_rust_bounded_type_target(node)?;
            }
            _ => {
                let compact = compact_rust_type_text(node, src);
                return (!compact.is_empty()).then_some(compact);
            }
        }
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/languages/rust.rs"]
mod tests;
