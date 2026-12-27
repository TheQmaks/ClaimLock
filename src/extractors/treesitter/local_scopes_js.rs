use std::collections::{BTreeSet, HashSet};
use std::sync::Arc;

use tree_sitter::Node;

use crate::errors::ClaimLockError;
use crate::extractors::languages::{
    JsDeclRhsRequire, JsFnHeaderItem, MAX_AST_DEPTH,
    classify_js_decl_rhs_dynamic_import_with_ancestors,
    classify_js_decl_rhs_require_with_ancestors, collect_js_fn_header_parts,
    collect_js_fn_param_names, collect_js_type_param_names, decode_js_string_literal,
    extract_cjs_require_target, extract_js_dynamic_import_rhs_target,
    extract_js_scope_bindings_with_parent, extract_js_static_dynamic_import_arg,
    extract_js_static_require_arg, extract_ts_import_dep_target_with_ancestors, node_text,
};

use super::deps::{DepAccum, DepSink, DepWalkEvent, ast_depth_error};
use super::import_lookup::ImportLookup;
use super::local_scopes::{
    LocalImportFrame, charge_and_emit_scope_imports, check_scope_limits, push_children_rev,
};
use super::local_scopes_js_multi::emit_js_multi_call_deps;
pub(super) use super::local_scopes_js_multi::emit_js_multi_ident_deps_with_ancestors;
use super::{ExtractionBudget, ParsedSource};

pub(super) fn emit_js_reexport_dep(
    spec_node: Node<'_>,
    source: Node<'_>,
    src: &[u8],
    deps: &mut BTreeSet<String>,
) {
    let module = decode_js_string_literal(node_text(source, src));
    if module.is_empty() {
        return;
    }
    let orig = if spec_node.kind() == "namespace_export" {
        String::new()
    } else {
        spec_node
            .child_by_field_name("name")
            .map_or_else(String::new, |n| decode_js_string_literal(node_text(n, src)))
    };
    if orig.is_empty() {
        deps.insert(format!("import:{module}"));
    } else {
        deps.insert(format!("import:{module}.{orig}"));
    }
}

pub(super) fn emit_js_require_dep_with_ancestors(
    parsed: &ParsedSource,
    node: Node<'_>,
    ancestors: Option<&[Node<'_>]>,
    src: &[u8],
    active_imports: ImportLookup<'_>,
    sink: &mut DepSink<'_>,
) -> Result<(), ClaimLockError> {
    if node.kind() != "call_expression" {
        return Ok(());
    }
    if extract_js_static_dynamic_import_arg(node, src).is_some() {
        match classify_js_decl_rhs_dynamic_import_with_ancestors(
            node,
            ancestors,
            src,
            Some(sink.ts_using_seq_cache_mut()),
        ) {
            Some(JsDeclRhsRequire::Scoped) => {}
            Some(JsDeclRhsRequire::TopLevel(val)) => {
                if let Some(target) = extract_js_dynamic_import_rhs_target(val, src) {
                    sink.insert(format!("import:{target}"))?;
                }
            }
            None => {
                if let Some(target) =
                    extract_ts_import_dep_target_with_ancestors(node, ancestors, src)
                {
                    sink.insert(format!("import:{target}"))?;
                }
            }
        }
        return Ok(());
    }
    if parsed.js_root_shadows_require()
        || active_imports.is_shadowed("require")
        || active_imports.get("require").is_some()
    {
        return Ok(());
    }
    let Some(module) = extract_js_static_require_arg(node, src) else {
        return Ok(());
    };
    match classify_js_decl_rhs_require_with_ancestors(
        node,
        ancestors,
        src,
        Some(sink.ts_using_seq_cache_mut()),
    ) {
        Some(JsDeclRhsRequire::Scoped) => {}
        Some(JsDeclRhsRequire::TopLevel(val)) => {
            if let Some(target) = extract_cjs_require_target(val, src) {
                sink.insert(format!("import:{target}"))?;
            }
        }
        None => {
            sink.insert(format!("import:{module}"))?;
        }
    }
    Ok(())
}

pub(super) fn emit_js_node_deps_with_ancestors(
    parsed: &ParsedSource,
    node: Node<'_>,
    ancestors: Option<&[Node<'_>]>,
    src: &[u8],
    active_imports: ImportLookup<'_>,
    sink: &mut DepSink<'_>,
) -> Result<(), ClaimLockError> {
    emit_js_require_dep_with_ancestors(parsed, node, ancestors, src, active_imports, sink)?;
    emit_js_multi_call_deps(node, src, active_imports, sink)
}

fn cached_js_type_params(parsed: &ParsedSource, owner: Node<'_>) -> Option<Arc<HashSet<String>>> {
    let src = parsed.source_bytes();
    parsed.get_or_insert_js_type_params(owner.id(), || collect_js_type_param_names(owner, src))
}

pub(super) fn try_enter_js_local_scope<'tree>(
    acc: &mut DepAccum<'_>,
    local_scopes: &mut Vec<LocalImportFrame>,
    node: Node<'tree>,
    depth: usize,
    parent: Option<Node<'tree>>,
    stack: &mut Vec<DepWalkEvent<'tree>>,
) -> Result<bool, ClaimLockError> {
    let src = acc.parsed.source_bytes();
    if is_js_fn_header_owner(node.kind()) {
        return enter_js_fn_header_scope(acc, node, depth, stack);
    }
    if is_js_type_or_class_expr_owner(node.kind()) {
        return enter_js_type_or_class_expr_scope(acc, node, depth, stack);
    }
    if node.kind() == "enum_body" {
        return enter_js_enum_body_scope(acc, node, depth, stack);
    }
    if node.kind() == "index_signature" {
        return Ok(enter_ts_mapped_type_scope(src, node, depth, stack));
    }
    if node.kind() == "conditional_type" {
        return Ok(enter_ts_conditional_infer_scope(src, node, depth, stack));
    }
    if is_js_scope_body(node) {
        return enter_js_scope_body(acc, local_scopes, node, depth, parent, stack);
    }
    Ok(false)
}

fn is_js_fn_header_owner(kind: &str) -> bool {
    matches!(
        kind,
        "function_declaration"
            | "generator_function_declaration"
            | "function_expression"
            | "generator_function"
            | "arrow_function"
            | "method_definition"
            | "function_signature"
            | "method_signature"
            | "abstract_method_signature"
            | "call_signature"
            | "construct_signature"
            | "function_type"
            | "constructor_type"
    )
}

fn is_js_type_or_class_expr_owner(kind: &str) -> bool {
    matches!(
        kind,
        "class"
            | "class_declaration"
            | "abstract_class_declaration"
            | "interface_declaration"
            | "type_alias_declaration"
    )
}

fn enter_js_type_or_class_expr_scope<'tree>(
    acc: &mut DepAccum<'_>,
    node: Node<'tree>,
    depth: usize,
    stack: &mut Vec<DepWalkEvent<'tree>>,
) -> Result<bool, ClaimLockError> {
    let src = acc.parsed.source_bytes();
    let mut shadowed = HashSet::new();
    let mut type_shadowed = HashSet::new();
    let shared_type_shadowed = cached_js_type_params(acc.parsed, node);
    if node.kind() == "class"
        && let Some(n) = node.child_by_field_name("name")
    {
        let text = node_text(n, src).trim();
        if !text.is_empty() {
            shadowed.insert(text.to_owned());
            type_shadowed.insert(text.to_owned());
        }
    }
    if shadowed.is_empty() && type_shadowed.is_empty() && shared_type_shadowed.is_none() {
        return Ok(false);
    }
    if let Some(ref tp) = shared_type_shadowed {
        acc.budget.charge_visits(tp.len(), acc.target_label)?;
    }
    let frame = LocalImportFrame {
        shadowed,
        type_shadowed,
        shared_type_shadowed,
        ..LocalImportFrame::default()
    };
    stack.push(DepWalkEvent::PopLocalScope);
    let inner_start = stack.len();
    let mut decorators = Vec::new();
    let mut cur = node.walk();
    for child in node.children(&mut cur) {
        if child.kind() == "decorator" {
            decorators.push(child);
        } else {
            stack.push(DepWalkEvent::Enter(child, depth + 1));
        }
    }
    stack[inner_start..].reverse();
    stack.push(DepWalkEvent::PushLocalFrame(Box::new(frame)));
    for dec in decorators.into_iter().rev() {
        stack.push(DepWalkEvent::Enter(dec, depth + 1));
    }
    Ok(true)
}

fn push_fn_header_item<'tree>(
    stack: &mut Vec<DepWalkEvent<'tree>>,
    item: JsFnHeaderItem<'tree>,
    depth: usize,
    reverse_after: bool,
) {
    let start = stack.len();
    for p in item.parents.into_iter().flatten() {
        stack.push(DepWalkEvent::PushAncestor(p));
    }
    stack.push(DepWalkEvent::Enter(item.node, depth + item.depth_off));
    for p in item.parents.into_iter().flatten() {
        let _ = p;
        stack.push(DepWalkEvent::PopAncestor);
    }
    if !reverse_after {
        stack[start..].reverse();
    }
}

fn enter_js_fn_header_scope<'tree>(
    acc: &mut DepAccum<'_>,
    node: Node<'tree>,
    depth: usize,
    stack: &mut Vec<DepWalkEvent<'tree>>,
) -> Result<bool, ClaimLockError> {
    let src = acc.parsed.source_bytes();
    let mut shadowed = HashSet::new();
    let shared_type_shadowed = cached_js_type_params(acc.parsed, node);
    if matches!(node.kind(), "function_expression" | "generator_function")
        && let Some(n) = node.child_by_field_name("name")
    {
        let text = node_text(n, src).trim();
        if !text.is_empty() {
            shadowed.insert(text.to_owned());
        }
    }
    collect_js_fn_param_names(node, src, &mut shadowed);
    if shadowed.is_empty() && shared_type_shadowed.is_none() {
        return Ok(false);
    }
    if let Some(ref tp) = shared_type_shadowed {
        acc.budget.charge_visits(tp.len(), acc.target_label)?;
    }
    let frame = LocalImportFrame {
        shadowed,
        shared_type_shadowed,
        ..LocalImportFrame::default()
    };
    let parts = collect_js_fn_header_parts(node);
    stack.push(DepWalkEvent::PopLocalScope);
    let inner_start = stack.len();
    for item in parts.inner {
        push_fn_header_item(stack, item, depth, true);
    }
    stack[inner_start..].reverse();
    stack.push(DepWalkEvent::PushLocalFrame(Box::new(frame)));
    for item in parts.outer.into_iter().rev() {
        push_fn_header_item(stack, item, depth, false);
    }
    Ok(true)
}

fn collect_js_enum_member_names(body: Node<'_>, src: &[u8]) -> HashSet<String> {
    let mut out = HashSet::new();
    let mut cur = body.walk();
    for child in body.children(&mut cur) {
        let name_node = match child.kind() {
            "property_identifier" => Some(child),
            "enum_assignment" => child
                .child_by_field_name("name")
                .filter(|n| n.kind() == "property_identifier"),
            _ => None,
        };
        if let Some(n) = name_node {
            let text = node_text(n, src).trim();
            if !text.is_empty() {
                out.insert(text.to_owned());
            }
        }
    }
    out
}

fn enter_js_enum_body_scope<'tree>(
    acc: &mut DepAccum<'_>,
    body: Node<'tree>,
    depth: usize,
    stack: &mut Vec<DepWalkEvent<'tree>>,
) -> Result<bool, ClaimLockError> {
    let src = acc.parsed.source_bytes();
    let shadowed = acc
        .parsed
        .get_or_insert_js_enum_members(body.id(), || collect_js_enum_member_names(body, src));
    if shadowed.is_empty() {
        return Ok(false);
    }
    acc.budget.charge_visits(shadowed.len(), acc.target_label)?;
    let frame = LocalImportFrame::shared_shadow(shadowed);
    stack.push(DepWalkEvent::PopLocalScope);
    push_children_rev(body, depth + 1, None, stack);
    stack.push(DepWalkEvent::PushLocalFrame(Box::new(frame)));
    Ok(true)
}

fn enter_ts_mapped_type_scope<'tree>(
    src: &[u8],
    index_sig: Node<'tree>,
    depth: usize,
    stack: &mut Vec<DepWalkEvent<'tree>>,
) -> bool {
    let mapped = {
        let mut cur = index_sig.walk();
        index_sig
            .named_children(&mut cur)
            .find(|c| c.kind() == "mapped_type_clause")
    };
    let Some(clause) = mapped else {
        return false;
    };
    let Some(name_node) = clause.child_by_field_name("name") else {
        return false;
    };
    let key = node_text(name_node, src).trim();
    if key.is_empty() {
        return false;
    }
    let mut type_shadowed = HashSet::new();
    type_shadowed.insert(key.to_owned());
    let frame = LocalImportFrame {
        type_shadowed,
        ..LocalImportFrame::default()
    };
    let constraint = clause.child_by_field_name("type");
    let alias = clause.child_by_field_name("alias");
    stack.push(DepWalkEvent::PopLocalScope);
    push_children_rev(index_sig, depth + 1, Some(clause.id()), stack);
    if let Some(alias_node) = alias {
        stack.push(DepWalkEvent::PopAncestor);
        stack.push(DepWalkEvent::Enter(alias_node, depth + 2));
        stack.push(DepWalkEvent::PushAncestor(clause));
    }
    stack.push(DepWalkEvent::PushLocalFrame(Box::new(frame)));
    if let Some(ty_node) = constraint {
        stack.push(DepWalkEvent::PopAncestor);
        stack.push(DepWalkEvent::Enter(ty_node, depth + 2));
        stack.push(DepWalkEvent::PushAncestor(clause));
    }
    true
}

fn collect_ts_infer_names(right: Node<'_>, src: &[u8], out: &mut HashSet<String>) {
    let mut stack = vec![(right, 0usize)];
    while let Some((node, d)) = stack.pop() {
        if d >= MAX_AST_DEPTH {
            continue;
        }
        if node.kind() == "infer_type" {
            let mut cur = node.walk();
            if let Some(id) = node
                .named_children(&mut cur)
                .find(|c| c.kind() == "type_identifier")
            {
                let text = node_text(id, src).trim();
                if !text.is_empty() {
                    out.insert(text.to_owned());
                }
            }
        }
        let mut cur = node.walk();
        for child in node.named_children(&mut cur) {
            if child.kind() != "conditional_type"
                && (child.child_count() > 0 || child.kind() == "infer_type")
            {
                stack.push((child, d + 1));
            }
        }
    }
}

fn enter_ts_conditional_infer_scope<'tree>(
    src: &[u8],
    cond: Node<'tree>,
    depth: usize,
    stack: &mut Vec<DepWalkEvent<'tree>>,
) -> bool {
    let (Some(right), Some(consequence)) = (
        cond.child_by_field_name("right"),
        cond.child_by_field_name("consequence"),
    ) else {
        return false;
    };
    let mut type_shadowed = HashSet::new();
    collect_ts_infer_names(right, src, &mut type_shadowed);
    if type_shadowed.is_empty() {
        return false;
    }
    let mut frame = Some(LocalImportFrame {
        type_shadowed,
        ..LocalImportFrame::default()
    });
    let start = stack.len();
    let mut cur = cond.walk();
    for child in cond.children(&mut cur) {
        if child.id() == consequence.id()
            && let Some(f) = frame.take()
        {
            stack.push(DepWalkEvent::PushLocalFrame(Box::new(f)));
            stack.push(DepWalkEvent::Enter(child, depth + 1));
            stack.push(DepWalkEvent::PopLocalScope);
        } else {
            stack.push(DepWalkEvent::Enter(child, depth + 1));
        }
    }
    stack[start..].reverse();
    true
}

fn is_js_scope_body(node: Node<'_>) -> bool {
    matches!(
        node.kind(),
        "statement_block" | "switch_body" | "for_statement" | "for_in_statement" | "catch_clause"
    )
}

fn is_js_function_body_with_parent(node: Node<'_>, parent: Option<Node<'_>>) -> bool {
    node.kind() == "statement_block"
        && parent.or_else(|| node.parent()).is_some_and(|p| {
            p.kind() == "class_static_block"
                || ((is_js_fn_header_owner(p.kind())
                    || matches!(p.kind(), "internal_module" | "module"))
                    && p.child_by_field_name("body")
                        .is_some_and(|b| b.id() == node.id()))
        })
}

fn js_require_already_shadowed(parsed: &ParsedSource, frames: &[LocalImportFrame]) -> bool {
    parsed.js_root_shadows_require()
        || parsed.imports().map.contains_key("require")
        || frames
            .iter()
            .any(|f| f.is_name_shadowed("require") || f.map.contains_key("require"))
}

enum EnclosingJsEntry<'tree> {
    HeaderShadow {
        shadowed: HashSet<String>,
        type_shadowed: HashSet<String>,
        shared_type_shadowed: Option<Arc<HashSet<String>>>,
    },
    EnumShadow(Arc<HashSet<String>>),
    Body(Node<'tree>, bool, Option<Node<'tree>>),
}

pub(super) fn build_js_enclosing_scopes(
    parsed: &ParsedSource,
    sym_node: Node<'_>,
    target_label: &str,
    budget: &mut ExtractionBudget,
) -> Result<Vec<LocalImportFrame>, ClaimLockError> {
    let src = parsed.source_bytes();
    let entries = collect_js_enclosing_entries(parsed, sym_node, src, target_label)?;
    if entries.is_empty() {
        return Ok(Vec::new());
    }
    let mut frames = Vec::new();
    for entry in entries {
        match entry {
            EnclosingJsEntry::HeaderShadow {
                shadowed,
                type_shadowed,
                shared_type_shadowed,
            } => {
                if let Some(ref tp) = shared_type_shadowed {
                    budget.charge_visits(tp.len(), target_label)?;
                }
                frames.push(LocalImportFrame {
                    shadowed,
                    type_shadowed,
                    shared_type_shadowed,
                    ..LocalImportFrame::default()
                });
            }
            EnclosingJsEntry::EnumShadow(shadowed) => {
                budget.charge_visits(shadowed.len(), target_label)?;
                frames.push(LocalImportFrame::shared_shadow(shadowed));
            }
            EnclosingJsEntry::Body(scope_node, is_fn_body, parent) => {
                let req_shadowed = js_require_already_shadowed(parsed, &frames);
                let bindings = extract_js_scope_bindings_with_parent(
                    scope_node,
                    is_fn_body,
                    req_shadowed,
                    parent,
                    src,
                );
                check_scope_limits(bindings.depth_exceeded, bindings.exhausted, target_label)?;
                if bindings.map.is_empty()
                    && bindings.multi_map.is_empty()
                    && bindings.shadowed.is_empty()
                    && bindings.type_shadowed.is_empty()
                {
                    continue;
                }
                let multi_len: usize = bindings.multi_map.values().map(Vec::len).sum();
                budget.charge_visits(
                    bindings
                        .map
                        .len()
                        .saturating_add(bindings.all.len())
                        .saturating_add(multi_len),
                    target_label,
                )?;
                let mut frame = LocalImportFrame::from_parts(
                    bindings.map,
                    Vec::new(),
                    bindings.shadowed,
                    HashSet::new(),
                    false,
                )
                .with_type_shadowed(bindings.type_shadowed);
                frame.js_multi = (!bindings.multi_map.is_empty())
                    .then_some((scope_node.id(), bindings.multi_map));
                frames.push(frame);
            }
        }
    }
    Ok(frames)
}

fn collect_js_enclosing_entries<'tree>(
    parsed: &ParsedSource,
    sym_node: Node<'tree>,
    src: &[u8],
    target_label: &str,
) -> Result<Vec<EnclosingJsEntry<'tree>>, ClaimLockError> {
    let mut entries = Vec::new();
    let mut cur = sym_node.parent();
    let mut depth = 0usize;
    while let Some(node) = cur {
        if depth > MAX_AST_DEPTH {
            return Err(ast_depth_error(target_label));
        }
        let next_parent = node.parent();
        if is_js_scope_body(node) {
            entries.push(EnclosingJsEntry::Body(
                node,
                is_js_function_body_with_parent(node, next_parent),
                next_parent,
            ));
        } else if node.kind() == "enum_body" {
            let shadowed = parsed.get_or_insert_js_enum_members(node.id(), || {
                collect_js_enum_member_names(node, src)
            });
            if !shadowed.is_empty() {
                entries.push(EnclosingJsEntry::EnumShadow(shadowed));
            }
        } else if is_js_fn_header_owner(node.kind()) || is_js_type_or_class_expr_owner(node.kind())
        {
            let mut shadowed = HashSet::new();
            let mut type_shadowed = HashSet::new();
            let shared_type_shadowed = cached_js_type_params(parsed, node);
            if matches!(
                node.kind(),
                "class" | "function_expression" | "generator_function"
            ) && let Some(n) = node.child_by_field_name("name")
            {
                let text = node_text(n, src).trim();
                if !text.is_empty() {
                    shadowed.insert(text.to_owned());
                    if node.kind() == "class" {
                        type_shadowed.insert(text.to_owned());
                    }
                }
            }
            if !shadowed.is_empty() || !type_shadowed.is_empty() || shared_type_shadowed.is_some() {
                entries.push(EnclosingJsEntry::HeaderShadow {
                    shadowed,
                    type_shadowed,
                    shared_type_shadowed,
                });
            }
        }
        cur = next_parent;
        depth += 1;
    }
    entries.reverse();
    Ok(entries)
}

fn enter_js_scope_body<'tree>(
    acc: &mut DepAccum<'_>,
    local_scopes: &mut Vec<LocalImportFrame>,
    scope_node: Node<'tree>,
    depth: usize,
    parent: Option<Node<'tree>>,
    stack: &mut Vec<DepWalkEvent<'tree>>,
) -> Result<bool, ClaimLockError> {
    let src = acc.parsed.source_bytes();
    let req_shadowed = js_require_already_shadowed(acc.parsed, local_scopes);
    let bindings = extract_js_scope_bindings_with_parent(
        scope_node,
        is_js_function_body_with_parent(scope_node, parent),
        req_shadowed,
        parent,
        src,
    );
    check_scope_limits(
        bindings.depth_exceeded,
        bindings.exhausted,
        acc.target_label,
    )?;
    if bindings.is_empty() {
        return Ok(false);
    }
    let multi_len: usize = bindings.multi_map.values().map(Vec::len).sum();
    charge_and_emit_scope_imports(
        acc,
        bindings.map.len().saturating_add(multi_len),
        &bindings.all,
    )?;
    if bindings.map.is_empty()
        && bindings.multi_map.is_empty()
        && bindings.shadowed.is_empty()
        && bindings.type_shadowed.is_empty()
    {
        return Ok(false);
    }
    let mut frame = LocalImportFrame::from_parts(
        bindings.map,
        Vec::new(),
        bindings.shadowed,
        HashSet::new(),
        false,
    )
    .with_type_shadowed(bindings.type_shadowed);
    frame.js_multi =
        (!bindings.multi_map.is_empty()).then_some((scope_node.id(), bindings.multi_map));
    local_scopes.push(frame);
    stack.push(DepWalkEvent::PopLocalScope);
    push_children_rev(scope_node, depth + 1, None, stack);
    Ok(true)
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/treesitter/local_scopes_js.rs"]
mod tests;
