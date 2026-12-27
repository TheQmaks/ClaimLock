use std::collections::{BTreeSet, HashSet};

use tree_sitter::Node;

use crate::errors::ClaimLockError;
use crate::extractors::languages::{
    MAX_AST_DEPTH, build_python_class_timeline, collect_python_comp_target_names,
    collect_python_lambda_walrus_names, collect_python_param_names,
    collect_python_type_param_names, extract_python_scope_bindings,
};

use super::deps::DepAccum;
use super::deps::{DepWalkEvent, ast_depth_error};
use super::local_scopes::{
    LocalFrameKind, LocalImportFrame, charge_and_emit_scope_imports, check_scope_limits,
    has_visible_class_frame, push_body_with_shadow_frame, push_children_rev,
};
use super::local_scopes_py_class::{handle_python_class_body_stmt, handle_python_inline_import};
use super::{ExtractionBudget, ParsedSource};

pub(super) fn try_enter_python_local_scope<'tree>(
    acc: &mut DepAccum<'_>,
    local_scopes: &mut Vec<LocalImportFrame>,
    node: Node<'tree>,
    parent: Option<Node<'tree>>,
    depth: usize,
    stack: &mut Vec<DepWalkEvent<'tree>>,
) -> Result<bool, ClaimLockError> {
    let src = acc.parsed.source_bytes();
    if matches!(
        node.kind(),
        "import_statement" | "import_from_statement" | "future_import_statement"
    ) {
        return handle_python_inline_import(acc, local_scopes, node);
    }
    if is_python_scope_body(node, parent) {
        return enter_python_body_scope(acc, local_scopes, node, parent, depth, stack);
    }
    if node.kind() == "lambda" {
        return Ok(enter_python_lambda(src, local_scopes, node, depth, stack));
    }
    if is_python_comprehension(node.kind()) {
        return Ok(enter_python_comprehension(
            src,
            local_scopes,
            node,
            depth,
            stack,
        ));
    }
    if has_visible_class_frame(local_scopes) {
        return handle_python_class_body_stmt(acc, local_scopes, node, depth, stack);
    }
    if matches!(
        node.kind(),
        "function_definition" | "class_definition" | "type_alias_statement"
    ) {
        return Ok(push_python_type_params_if_any(src, node, depth, stack));
    }
    Ok(false)
}

pub(super) fn push_python_type_params_children<'tree>(
    node: Node<'tree>,
    tp: HashSet<String>,
    lazy_tp_frame: Option<Box<LocalImportFrame>>,
    depth: usize,
    stack: &mut Vec<DepWalkEvent<'tree>>,
) {
    let frame = LocalImportFrame::type_params(tp);
    if node.kind() != "function_definition" {
        stack.push(DepWalkEvent::PopLocalScope);
        let inner_start = stack.len();
        let mut cur = node.walk();
        let mut lazy = lazy_tp_frame;
        for child in node.children(&mut cur) {
            if child.kind() == "type_parameter"
                && let Some(lf) = lazy.take()
            {
                stack.push(DepWalkEvent::PushLocalFrame(lf));
                stack.push(DepWalkEvent::Enter(child, depth + 1));
                stack.push(DepWalkEvent::PopLocalScope);
            } else {
                stack.push(DepWalkEvent::Enter(child, depth + 1));
            }
        }
        stack[inner_start..].reverse();
        stack.push(DepWalkEvent::PushLocalFrame(Box::new(frame)));
        return;
    }
    // PEP 695: default parameter values evaluate in the enclosing scope outside `[T]`,
    // while annotations and body evaluate inside `[T]`, and `[T]` bounds evaluate lazily
    // against the completed enclosing class body.
    let params_id = node.child_by_field_name("parameters").map(|p| p.id());
    let mut default_values = Vec::new();
    let mut lazy = lazy_tp_frame;
    stack.push(DepWalkEvent::PopLocalScope);
    let inner_start = stack.len();
    let mut cur = node.walk();
    for child in node.children(&mut cur) {
        if child.kind() == "type_parameter"
            && let Some(lf) = lazy.take()
        {
            stack.push(DepWalkEvent::PushLocalFrame(lf));
            stack.push(DepWalkEvent::Enter(child, depth + 1));
            stack.push(DepWalkEvent::PopLocalScope);
        } else if Some(child.id()) == params_id {
            let mut pcur = child.walk();
            for param in child.named_children(&mut pcur) {
                if matches!(
                    param.kind(),
                    "default_parameter" | "typed_default_parameter"
                ) && let Some(val) = param.child_by_field_name("value")
                {
                    default_values.push((child, param, val));
                    let mut sub_cur = param.walk();
                    for sub in param.children(&mut sub_cur) {
                        if sub.id() != val.id() {
                            stack.push(DepWalkEvent::PushAncestor(child));
                            stack.push(DepWalkEvent::PushAncestor(param));
                            stack.push(DepWalkEvent::Enter(sub, depth + 3));
                            stack.push(DepWalkEvent::PopAncestor);
                            stack.push(DepWalkEvent::PopAncestor);
                        }
                    }
                } else {
                    stack.push(DepWalkEvent::PushAncestor(child));
                    stack.push(DepWalkEvent::Enter(param, depth + 2));
                    stack.push(DepWalkEvent::PopAncestor);
                }
            }
        } else {
            stack.push(DepWalkEvent::Enter(child, depth + 1));
        }
    }
    stack[inner_start..].reverse();
    stack.push(DepWalkEvent::PushLocalFrame(Box::new(frame)));
    for (params, param, val) in default_values.into_iter().rev() {
        stack.push(DepWalkEvent::PopAncestor);
        stack.push(DepWalkEvent::PopAncestor);
        stack.push(DepWalkEvent::Enter(val, depth + 3));
        stack.push(DepWalkEvent::PushAncestor(param));
        stack.push(DepWalkEvent::PushAncestor(params));
    }
}

fn push_python_type_params_if_any<'tree>(
    src: &[u8],
    node: Node<'tree>,
    depth: usize,
    stack: &mut Vec<DepWalkEvent<'tree>>,
) -> bool {
    let mut tp = HashSet::new();
    collect_python_type_param_names(node, src, &mut tp);
    if tp.is_empty() {
        return false;
    }
    push_python_type_params_children(node, tp, None, depth, stack);
    true
}

fn is_python_comprehension(kind: &str) -> bool {
    matches!(
        kind,
        "list_comprehension"
            | "set_comprehension"
            | "dictionary_comprehension"
            | "generator_expression"
    )
}

fn enter_python_lambda<'tree>(
    src: &[u8],
    local_scopes: &[LocalImportFrame],
    node: Node<'tree>,
    depth: usize,
    stack: &mut Vec<DepWalkEvent<'tree>>,
) -> bool {
    let Some(body) = node.child_by_field_name("body") else {
        return false;
    };
    let mut shadowed = HashSet::new();
    if let Some(params) = node.child_by_field_name("parameters") {
        collect_python_param_names(params, src, &mut shadowed);
    }
    collect_python_lambda_walrus_names(body, src, &mut shadowed);
    if shadowed.is_empty() && !has_visible_class_frame(local_scopes) {
        return false;
    }
    push_body_with_shadow_frame(node, body, shadowed, depth, stack);
    true
}

// PEP 227 / PEP 709: only the first `for_in_clause`'s `right` iterable is evaluated in the
// enclosing class scope (and before the comprehension's own target variables are bound).
fn enter_python_comprehension<'tree>(
    src: &[u8],
    local_scopes: &[LocalImportFrame],
    node: Node<'tree>,
    depth: usize,
    stack: &mut Vec<DepWalkEvent<'tree>>,
) -> bool {
    let mut shadowed = HashSet::new();
    collect_python_comp_target_names(node, src, &mut shadowed);
    if shadowed.is_empty() && !has_visible_class_frame(local_scopes) {
        return false;
    }
    let mut cur = node.walk();
    let first_for = node
        .children(&mut cur)
        .find(|c| c.kind() == "for_in_clause");
    let first_right = first_for.and_then(|f| f.child_by_field_name("right"));
    let frame = LocalImportFrame {
        shadowed,
        ..LocalImportFrame::default()
    };
    stack.push(DepWalkEvent::PopLocalScope);
    let start = stack.len();
    let mut child_cur = node.walk();
    for child in node.children(&mut child_cur) {
        if first_for.is_some_and(|f| f.id() == child.id()) {
            let mut fcur = child.walk();
            for sub in child.children(&mut fcur) {
                if first_right.is_none_or(|r| r.id() != sub.id()) {
                    stack.push(DepWalkEvent::PushAncestor(child));
                    stack.push(DepWalkEvent::Enter(sub, depth + 2));
                    stack.push(DepWalkEvent::PopAncestor);
                }
            }
        } else {
            stack.push(DepWalkEvent::Enter(child, depth + 1));
        }
    }
    stack[start..].reverse();
    stack.push(DepWalkEvent::PushLocalFrame(Box::new(frame)));
    if let (Some(ff), Some(right)) = (first_for, first_right) {
        stack.push(DepWalkEvent::PopAncestor);
        stack.push(DepWalkEvent::Enter(right, depth + 2));
        stack.push(DepWalkEvent::PushAncestor(ff));
    }
    true
}

enum EnclosingPyEntry<'tree> {
    TypeParams(HashSet<String>),
    Body(Node<'tree>, bool, Option<Node<'tree>>),
}

pub(super) fn build_python_enclosing_scopes(
    parsed: &ParsedSource,
    sym_node: Node<'_>,
    target_label: &str,
    budget: &mut ExtractionBudget,
) -> Result<Vec<LocalImportFrame>, ClaimLockError> {
    let src = parsed.source_bytes();
    let mut entries = Vec::new();
    let mut cur = sym_node.parent();
    let mut depth = 0usize;
    let mut saw_scope = false;
    while let Some(node) = cur {
        if depth > MAX_AST_DEPTH {
            return Err(ast_depth_error(target_label));
        }
        if node.kind() == "function_definition" {
            saw_scope = true;
            if let Some(body) = node.child_by_field_name("body") {
                entries.push(EnclosingPyEntry::Body(
                    body,
                    false,
                    node.child_by_field_name("parameters"),
                ));
            }
            let mut tp = HashSet::new();
            collect_python_type_param_names(node, src, &mut tp);
            if !tp.is_empty() {
                entries.push(EnclosingPyEntry::TypeParams(tp));
            }
        } else if node.kind() == "class_definition" {
            if !saw_scope && let Some(body) = node.child_by_field_name("body") {
                entries.push(EnclosingPyEntry::Body(body, true, None));
            }
            let mut tp = HashSet::new();
            collect_python_type_param_names(node, src, &mut tp);
            if !tp.is_empty() {
                entries.push(EnclosingPyEntry::TypeParams(tp));
            }
            saw_scope = true;
        }
        cur = node.parent();
        depth += 1;
    }
    if entries.is_empty() {
        return Ok(Vec::new());
    }
    entries.reverse();
    let mut frames = Vec::new();
    for entry in entries {
        push_enclosing_py_frame(parsed, entry, sym_node, target_label, budget, &mut frames)?;
    }
    Ok(frames)
}

fn push_enclosing_py_frame(
    parsed: &ParsedSource,
    entry: EnclosingPyEntry<'_>,
    sym_node: Node<'_>,
    target_label: &str,
    budget: &mut ExtractionBudget,
    frames: &mut Vec<LocalImportFrame>,
) -> Result<(), ClaimLockError> {
    let src = parsed.source_bytes();
    let is_type_alias = sym_node.kind() == "type_alias_statement";
    match entry {
        EnclosingPyEntry::TypeParams(tp) => frames.push(LocalImportFrame::type_params(tp)),
        EnclosingPyEntry::Body(body, true, _) => {
            if is_type_alias {
                let mut sym_tp = HashSet::new();
                collect_python_type_param_names(sym_node, src, &mut sym_tp);
                if !sym_tp.is_empty() {
                    frames.push(LocalImportFrame::type_params(sym_tp));
                }
            }
            let stop_before = if is_type_alias {
                body.end_byte()
            } else {
                sym_node.start_byte()
            };
            let timeline = parsed.get_or_insert_py_class_timeline(body.id(), || {
                build_python_class_timeline(body, src)
            });
            let (depth_exceeded, exhausted) = timeline.has_errors_before(stop_before);
            check_scope_limits(depth_exceeded, exhausted, target_label)?;
            budget.charge_visits(timeline.prior_charge_units(stop_before), target_label)?;
            frames.push(LocalImportFrame::for_py_class_timeline(
                timeline,
                stop_before,
                true,
            ));
        }
        EnclosingPyEntry::Body(body, false, params) => {
            let bindings = extract_python_scope_bindings(body, params, src);
            check_scope_limits(bindings.depth_exceeded, bindings.exhausted, target_label)?;
            if bindings.is_empty() {
                return Ok(());
            }
            let cond_count: usize = bindings.cond_imports.values().map(BTreeSet::len).sum();
            budget.charge_visits(
                bindings
                    .map
                    .len()
                    .saturating_add(cond_count)
                    .saturating_add(bindings.all.len()),
                target_label,
            )?;
            let wildcards = bindings
                .all
                .into_iter()
                .filter(|imp| imp == "*" || imp.ends_with(".*"))
                .collect();
            frames.push(
                LocalImportFrame::from_parts(
                    bindings.map,
                    wildcards,
                    bindings.shadowed,
                    bindings.globals,
                    false,
                )
                .with_py_cond_imports(body.id(), bindings.cond_imports),
            );
        }
    }
    Ok(())
}

fn is_python_scope_body(node: Node<'_>, known_parent: Option<Node<'_>>) -> bool {
    node.kind() == "block"
        && known_parent.or_else(|| node.parent()).is_some_and(|p| {
            matches!(p.kind(), "function_definition" | "class_definition")
                && p.child_by_field_name("body")
                    .is_some_and(|b| b.id() == node.id())
        })
}

fn enter_python_body_scope<'tree>(
    acc: &mut DepAccum<'_>,
    local_scopes: &mut Vec<LocalImportFrame>,
    body: Node<'tree>,
    known_parent: Option<Node<'tree>>,
    depth: usize,
    stack: &mut Vec<DepWalkEvent<'tree>>,
) -> Result<bool, ClaimLockError> {
    let parent = known_parent.or_else(|| body.parent());
    let is_class = parent.is_some_and(|p| p.kind() == "class_definition");
    if is_class {
        local_scopes.push(LocalImportFrame {
            class_origin_id: body.id(),
            kind: LocalFrameKind::Class,
            ..LocalImportFrame::default()
        });
        acc.py_cond.bump_unshadow_epoch();
        stack.push(DepWalkEvent::PopLocalScope);
        push_children_rev(body, depth + 1, None, stack);
        return Ok(true);
    }
    let params = parent.and_then(|p| p.child_by_field_name("parameters"));
    let bindings = extract_python_scope_bindings(body, params, acc.parsed.source_bytes());
    check_scope_limits(
        bindings.depth_exceeded,
        bindings.exhausted,
        acc.target_label,
    )?;
    let must_mask_class = has_visible_class_frame(local_scopes);
    if bindings.is_empty() && !must_mask_class {
        return Ok(false);
    }
    let cond_count: usize = bindings.cond_imports.values().map(BTreeSet::len).sum();
    charge_and_emit_scope_imports(
        acc,
        bindings.map.len().saturating_add(cond_count),
        &bindings.all,
    )?;
    let wildcards = bindings
        .all
        .into_iter()
        .filter(|imp| imp == "*" || imp.ends_with(".*"))
        .collect();
    local_scopes.push(
        LocalImportFrame::from_parts(
            bindings.map,
            wildcards,
            bindings.shadowed,
            bindings.globals,
            false,
        )
        .with_py_cond_imports(body.id(), bindings.cond_imports),
    );
    acc.py_cond.bump_unshadow_epoch();
    stack.push(DepWalkEvent::PopLocalScope);
    push_children_rev(body, depth + 1, None, stack);
    Ok(true)
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/treesitter/local_scopes_py.rs"]
mod tests;
