use std::borrow::Cow;

use tree_sitter::Node;

use super::js_ts_rebindings::has_static_modifier;
use super::js_ts_strings::decode_js_string_literal;
use super::{CachedSymbolIndex, CachedSymbolMatch, SymbolScopeId, node_text};

fn js_member_name<'a>(node: Node<'_>, src: &'a [u8]) -> Cow<'a, str> {
    if node.kind() == "string" {
        Cow::Owned(decode_js_string_literal(node_text(node, src)))
    } else {
        Cow::Borrowed(node_text(node, src))
    }
}

struct MethodGroup<'a, 'tree> {
    name: Cow<'a, str>,
    is_static: bool,
    is_abstract: bool,
    prefixes: Vec<Node<'tree>>,
    last: Node<'tree>,
}

fn flush_method_group(
    pending: &mut Option<MethodGroup<'_, '_>>,
    scope: SymbolScopeId,
    index: &mut CachedSymbolIndex,
) {
    if let Some(g) = pending.take() {
        index.push_path(
            scope,
            &[g.name.as_ref()],
            CachedSymbolMatch::with_prefix(g.last, &g.prefixes, None),
        );
    }
}

fn push_method_sig<'a, 'tree>(
    pending: &mut Option<MethodGroup<'a, 'tree>>,
    name: Cow<'a, str>,
    sig: Node<'tree>,
    decs: Vec<Node<'tree>>,
    scope: SymbolScopeId,
    index: &mut CachedSymbolIndex,
) {
    let is_static = has_static_modifier(sig);
    let is_abstract = sig.kind() == "abstract_method_signature";
    if pending
        .as_ref()
        .is_some_and(|g| g.name != name || g.is_static != is_static || g.is_abstract != is_abstract)
    {
        flush_method_group(pending, scope, index);
    }
    match pending.as_mut() {
        Some(g) => {
            g.prefixes.push(g.last);
            g.prefixes.extend(decs);
            g.last = sig;
        }
        None => {
            *pending = Some(MethodGroup {
                name,
                is_static,
                is_abstract,
                prefixes: decs,
                last: sig,
            });
        }
    }
}

pub(super) fn index_class_body(
    body: Node<'_>,
    src: &[u8],
    scope: SymbolScopeId,
    index: &mut CachedSymbolIndex,
    is_callable_value: fn(Node<'_>) -> bool,
) {
    let mut decs: Vec<Node<'_>> = Vec::new();
    let mut pending: Option<MethodGroup<'_, '_>> = None;
    let mut cursor = body.walk();
    for child in body.children(&mut cursor) {
        if !child.is_named() || child.kind() == "comment" {
            continue;
        }
        if child.kind() == "decorator" {
            decs.push(child);
            continue;
        }
        let member_decs = std::mem::take(&mut decs);
        match child.kind() {
            "method_signature" | "abstract_method_signature" => {
                match child.child_by_field_name("name") {
                    Some(n) => {
                        push_method_sig(
                            &mut pending,
                            js_member_name(n, src),
                            child,
                            member_decs,
                            scope,
                            index,
                        );
                    }
                    None => flush_method_group(&mut pending, scope, index),
                }
            }
            "method_definition" => match child.child_by_field_name("name") {
                Some(n) => {
                    let (name, is_static) = (js_member_name(n, src), has_static_modifier(child));
                    let mut prefixes = if let Some(mut g) = pending
                        .take_if(|g| !g.is_abstract && g.name == name && g.is_static == is_static)
                    {
                        g.prefixes.push(g.last);
                        g.prefixes
                    } else {
                        flush_method_group(&mut pending, scope, index);
                        Vec::new()
                    };
                    prefixes.extend(member_decs);
                    index.push_path(
                        scope,
                        &[name.as_ref()],
                        CachedSymbolMatch::with_prefix(child, &prefixes, None),
                    );
                }
                None => flush_method_group(&mut pending, scope, index),
            },
            "public_field_definition" | "field_definition" => {
                flush_method_group(&mut pending, scope, index);
                if let Some(name) = child
                    .child_by_field_name("name")
                    .or_else(|| child.child_by_field_name("property"))
                {
                    let val = child.child_by_field_name("value");
                    let val_node = val.filter(|&v| !is_callable_value(v));
                    let member_name = js_member_name(name, src);
                    index.push_path(
                        scope,
                        &[member_name.as_ref()],
                        CachedSymbolMatch::with_prefix(child, &member_decs, val_node),
                    );
                }
            }
            _ => flush_method_group(&mut pending, scope, index),
        }
    }
    flush_method_group(&mut pending, scope, index);
}

pub(super) fn index_interface_body(
    body: Node<'_>,
    src: &[u8],
    scope: SymbolScopeId,
    index: &mut CachedSymbolIndex,
) {
    let mut pending: Option<MethodGroup<'_, '_>> = None;
    let mut cursor = body.walk();
    for child in body.children(&mut cursor) {
        if !child.is_named() || child.kind() == "comment" {
            continue;
        }
        if child.kind() == "method_signature"
            && let Some(name) = child.child_by_field_name("name")
        {
            push_method_sig(
                &mut pending,
                js_member_name(name, src),
                child,
                Vec::new(),
                scope,
                index,
            );
            continue;
        }
        flush_method_group(&mut pending, scope, index);
        if child.kind() == "property_signature"
            && let Some(name) = child.child_by_field_name("name")
        {
            let member_name = js_member_name(name, src);
            index.push_path(
                scope,
                &[member_name.as_ref()],
                CachedSymbolMatch::new(child, None),
            );
        }
    }
    flush_method_group(&mut pending, scope, index);
}

pub(super) fn index_enum_body(
    body: Node<'_>,
    src: &[u8],
    scope: SymbolScopeId,
    index: &mut CachedSymbolIndex,
) {
    let mut last_explicit_val: Option<Node<'_>> = None;
    let mut implicit_offset = 0usize;
    let mut cursor = body.walk();
    for child in body.children(&mut cursor) {
        match child.kind() {
            "enum_assignment" => {
                let val = child.child_by_field_name("value");
                last_explicit_val = val;
                implicit_offset = 0;
                if let Some(name) = child.child_by_field_name("name") {
                    let member_name = js_member_name(name, src);
                    index.push_path(
                        scope,
                        &[member_name.as_ref()],
                        CachedSymbolMatch::new(child, val),
                    );
                }
            }
            "property_identifier" | "string" | "computed_property_name" => {
                let offset = if last_explicit_val.is_some() {
                    implicit_offset += 1;
                    implicit_offset
                } else {
                    let cur = implicit_offset;
                    implicit_offset += 1;
                    cur
                };
                let member_name = js_member_name(child, src);
                index.push_path(
                    scope,
                    &[member_name.as_ref()],
                    CachedSymbolMatch::new(child, None)
                        .with_ts_enum_implicit(last_explicit_val, offset),
                );
            }
            _ => {}
        }
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/languages/js_ts_members.rs"]
mod tests;
