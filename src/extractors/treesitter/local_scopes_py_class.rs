use std::collections::{BTreeMap, BTreeSet, HashSet};

use tree_sitter::Node;

use crate::errors::ClaimLockError;
use crate::extractors::languages::{
    MAX_AST_DEPTH, apply_python_import_map_to_frame, build_python_class_timeline,
    collect_python_ident_children, collect_python_type_param_names, extract_python_single_import,
    extract_python_type_alias_name, node_text, remove_import_and_dotted_children,
};

use super::deps::{DepAccum, DepWalkEvent, ast_depth_error};
use super::local_scopes::{
    LocalFrameKind, LocalImportFrame, charge_and_emit_scope_imports, check_scope_limits,
    push_children_rev, visible_class_frame, visible_class_frame_mut,
};
use super::local_scopes_py::push_python_type_params_children;
use super::local_scopes_py_class_stmts::{
    handle_class_assignment, handle_class_augmented_assignment, handle_class_short_circuit,
    handle_python_class_case_clause, handle_python_class_except, handle_python_class_with,
    push_class_control_flow,
};
use super::py_cond_emit::PyCondEmitState;

fn demote_import_and_dotted_children(
    map: &mut BTreeMap<String, String>,
    cond: &mut BTreeMap<String, BTreeSet<String>>,
    cond_max_dot_segments: &mut usize,
    name: &str,
) -> (bool, bool) {
    if name.is_empty() || map.is_empty() {
        return (false, false);
    }
    let mut removed = false;
    let mut cond_changed = false;
    if let Some(val) = map.remove(name) {
        removed = true;
        *cond_max_dot_segments = (*cond_max_dot_segments).max(1);
        cond_changed |= cond.entry(name.to_owned()).or_default().insert(val);
    }
    let mut start = String::with_capacity(name.len() + 1);
    start.push_str(name);
    start.push('.');
    let mut end = String::with_capacity(name.len() + 1);
    end.push_str(name);
    end.push('/');
    let keys: Vec<String> = map.range(start..end).map(|(k, _)| k.clone()).collect();
    for k in keys {
        if let Some(val) = map.remove(&k) {
            removed = true;
            let segs = k.bytes().filter(|&b| b == b'.').count() + 1;
            *cond_max_dot_segments = (*cond_max_dot_segments).max(segs);
            cond_changed |= cond.entry(k).or_default().insert(val);
        }
    }
    (removed, cond_changed)
}

impl LocalImportFrame {
    pub(super) fn apply_class_shadow(&mut self, names: Vec<String>) {
        let mut removed = false;
        let mut cond_changed = false;
        for name in names {
            if !self.is_class_global(&name) && !self.is_class_nonlocal(&name) {
                removed |= remove_import_and_dotted_children(&mut self.map, &name);
                cond_changed |=
                    remove_cond_import_and_dotted_children(&mut self.cond_imports, &name);
                cond_changed |=
                    self.class_cleared.insert(name.clone()) && self.class_timeline.is_some();
                self.shadowed.insert(name);
            }
        }
        if cond_changed {
            self.bump_cond_imports_version();
        }
        self.refresh_bounds_if_removed(removed);
    }

    pub(super) fn apply_class_del(&mut self, names: Vec<String>) {
        let mut removed = false;
        let mut cond_changed = false;
        for name in names {
            removed |= remove_import_and_dotted_children(&mut self.map, &name);
            cond_changed |= remove_cond_import_and_dotted_children(&mut self.cond_imports, &name);
            if self.is_class_global(&name) || self.is_class_nonlocal(&name) {
                continue;
            }
            cond_changed |=
                self.class_cleared.insert(name.clone()) && self.class_timeline.is_some();
            self.shadowed.remove(&name);
        }
        if cond_changed {
            self.bump_cond_imports_version();
        }
        self.refresh_bounds_if_removed(removed);
    }

    pub(super) fn apply_class_cond_del(&mut self, names: &[String]) {
        let mut removed = false;
        let mut cond_changed = false;
        for name in names {
            let (r, c) = demote_import_and_dotted_children(
                &mut self.map,
                &mut self.cond_imports,
                &mut self.cond_max_dot_segments,
                name,
            );
            removed |= r;
            cond_changed |= c;
            if !self.is_class_global(name) && !self.is_class_nonlocal(name) {
                self.shadowed.remove(name);
            }
        }
        if cond_changed {
            self.bump_cond_imports_version();
        }
        self.refresh_bounds_if_removed(removed);
    }
}

pub(super) fn apply_local_scope_event(
    local_scopes: &mut Vec<LocalImportFrame>,
    py_cond: &mut PyCondEmitState,
    event: DepWalkEvent<'_>,
) {
    match event {
        DepWalkEvent::PopLocalScope => {
            local_scopes.pop();
            py_cond.bump_unshadow_epoch();
        }
        DepWalkEvent::PushLocalFrame(frame) => {
            local_scopes.push(*frame);
            py_cond.bump_unshadow_epoch();
        }
        DepWalkEvent::ApplyLocalShadow(names) => {
            if let Some(frame) = local_scopes.last_mut() {
                frame.apply_local_shadow(names);
            }
        }
        DepWalkEvent::ClearPythonClassOverlays(names) => {
            py_cond.bump_unshadow_epoch();
            for frame in local_scopes.iter_mut().rev() {
                match frame.kind {
                    LocalFrameKind::ClassOverlay => {
                        for name in &names {
                            frame.shadowed.remove(name);
                        }
                    }
                    LocalFrameKind::TypeParam => {}
                    LocalFrameKind::Class => {
                        frame.apply_class_cond_del(&names);
                        break;
                    }
                    LocalFrameKind::Normal => break,
                }
            }
        }
        DepWalkEvent::ApplyPythonClassShadow(names) => {
            if let Some(frame) = visible_class_frame_mut(local_scopes) {
                frame.apply_class_shadow(names);
            }
        }
        DepWalkEvent::ApplyPythonClassDel(names) => {
            py_cond.bump_unshadow_epoch();
            for frame in local_scopes.iter_mut().rev() {
                match frame.kind {
                    LocalFrameKind::ClassOverlay => {
                        for name in &names {
                            frame.shadowed.remove(name);
                        }
                    }
                    LocalFrameKind::TypeParam => {}
                    LocalFrameKind::Class => {
                        frame.apply_class_del(names);
                        break;
                    }
                    LocalFrameKind::Normal => break,
                }
            }
        }
        DepWalkEvent::SetPythonClassCond(cond) => {
            if let Some(frame) = visible_class_frame_mut(local_scopes) {
                frame.class_cond_depth = cond;
            }
        }
        _ => {}
    }
}

fn bump_import_bounds(frame: &mut LocalImportFrame, key: &str) {
    frame.max_key_bytes = frame.max_key_bytes.max(key.len());
    let segs = key.bytes().filter(|&b| b == b'.').count() + 1;
    frame.max_dot_segments = frame.max_dot_segments.max(segs);
}

fn bump_cond_import_bounds(frame: &mut LocalImportFrame, key: &str) {
    let segs = key.bytes().filter(|&b| b == b'.').count() + 1;
    frame.cond_max_dot_segments = frame.cond_max_dot_segments.max(segs);
}

pub(super) fn remove_cond_import_and_dotted_children(
    map: &mut BTreeMap<String, BTreeSet<String>>,
    name: &str,
) -> bool {
    if name.is_empty() || map.is_empty() {
        return false;
    }
    let mut removed = map.remove(name).is_some();
    let mut start = String::with_capacity(name.len() + 1);
    start.push_str(name);
    start.push('.');
    let mut end = String::with_capacity(name.len() + 1);
    end.push_str(name);
    end.push('/');
    let keys: Vec<String> = map.range(start..end).map(|(k, _)| k.clone()).collect();
    for k in keys {
        map.remove(&k);
        removed = true;
    }
    removed
}

pub(super) fn handle_python_inline_import(
    acc: &mut DepAccum<'_>,
    local_scopes: &mut [LocalImportFrame],
    node: Node<'_>,
) -> Result<bool, ClaimLockError> {
    let Some(cond_depth) = visible_class_frame(local_scopes).map(|f| f.class_cond_depth) else {
        return Ok(true);
    };
    let (map, all, exhausted) = extract_python_single_import(node, acc.parsed.source_bytes());
    check_scope_limits(false, exhausted, acc.target_label)?;
    charge_and_emit_scope_imports(acc, map.len(), &all)?;
    if cond_depth > 0 {
        for frame in local_scopes.iter_mut().rev() {
            match frame.kind {
                LocalFrameKind::ClassOverlay => {
                    let mut changed = false;
                    for (k, v) in &map {
                        let root = k.split('.').next().unwrap_or(k.as_str());
                        if frame.shadowed.contains(k.as_str()) || frame.shadowed.contains(root) {
                            bump_cond_import_bounds(frame, k);
                            changed |= frame
                                .cond_imports
                                .entry(k.clone())
                                .or_default()
                                .insert(v.clone());
                        }
                    }
                    if changed {
                        frame.bump_cond_imports_version();
                    }
                }
                LocalFrameKind::TypeParam => {}
                LocalFrameKind::Class => {
                    let mut changed = false;
                    for (k, v) in map {
                        bump_cond_import_bounds(frame, &k);
                        changed |= frame.cond_imports.entry(k).or_default().insert(v);
                    }
                    if changed {
                        frame.bump_cond_imports_version();
                    }
                    break;
                }
                LocalFrameKind::Normal => break,
            }
        }
    } else if let Some(frame) = visible_class_frame_mut(local_scopes) {
        let mut cond_changed = false;
        for (k, v) in &map {
            bump_import_bounds(frame, k);
            if !k.contains('.') && v != k {
                cond_changed |= remove_cond_import_and_dotted_children(&mut frame.cond_imports, k);
            } else {
                cond_changed |= frame.cond_imports.remove(k).is_some();
            }
        }
        let prev_cleared = frame.class_cleared.len();
        apply_python_import_map_to_frame(
            &mut frame.map,
            &mut frame.shadowed,
            &mut frame.class_cleared,
            map,
        );
        if cond_changed
            || (frame.class_timeline.is_some() && frame.class_cleared.len() != prev_cleared)
        {
            frame.bump_cond_imports_version();
        }
    }
    Ok(true)
}

pub(super) fn handle_python_class_body_stmt<'tree>(
    acc: &mut DepAccum<'_>,
    local_scopes: &mut [LocalImportFrame],
    node: Node<'tree>,
    depth: usize,
    stack: &mut Vec<DepWalkEvent<'tree>>,
) -> Result<bool, ClaimLockError> {
    let src = acc.parsed.source_bytes();
    let cond_depth = visible_class_frame(local_scopes).map_or(0, |f| f.class_cond_depth);
    let mut depth_exceeded = false;
    let handled = match node.kind() {
        "global_statement" => {
            apply_class_scope_decl(local_scopes, node, src, true);
            acc.py_cond.bump_unshadow_epoch();
            true
        }
        "nonlocal_statement" => {
            apply_class_scope_decl(local_scopes, node, src, false);
            acc.py_cond.bump_unshadow_epoch();
            true
        }
        "delete_statement" => {
            push_class_delete_events(
                local_scopes,
                node,
                src,
                (depth, cond_depth),
                stack,
                &mut depth_exceeded,
            );
            true
        }
        "decorated_definition"
        | "function_definition"
        | "class_definition"
        | "type_alias_statement" => {
            handle_python_class_def_or_alias(acc, local_scopes, node, depth, cond_depth, stack)?
        }
        "named_expression" => handle_class_named_expr(node, src, depth, cond_depth, stack),
        "assignment" => {
            handle_class_assignment(src, node, depth, cond_depth, stack, &mut depth_exceeded)
        }
        "augmented_assignment" => {
            handle_class_augmented_assignment(src, node, depth, cond_depth, stack)
        }
        "boolean_operator"
        | "conditional_expression"
        | "comparison_operator"
        | "assert_statement" => handle_class_short_circuit(node, depth, cond_depth, stack),
        "with_statement" => handle_python_class_with(
            local_scopes,
            src,
            node,
            (depth, cond_depth),
            stack,
            &mut depth_exceeded,
        ),
        "if_statement" | "while_statement" | "for_statement" | "match_statement"
        | "try_statement" => {
            push_class_control_flow(node, depth, cond_depth, stack);
            true
        }
        "except_clause" | "except_group_clause" => {
            handle_python_class_except(src, node, depth, stack, &mut depth_exceeded)
        }
        "case_clause" => handle_python_class_case_clause(
            local_scopes,
            src,
            node,
            depth,
            stack,
            &mut depth_exceeded,
        ),
        _ => false,
    };
    if depth_exceeded {
        return Err(ast_depth_error(acc.target_label));
    }
    Ok(handled)
}

fn apply_class_scope_decl(
    local_scopes: &mut [LocalImportFrame],
    node: Node<'_>,
    src: &[u8],
    is_global: bool,
) {
    if let Some(frame) = visible_class_frame_mut(local_scopes) {
        let mut names = HashSet::new();
        collect_python_ident_children(node, src, &mut names);
        let mut cond_changed = false;
        for name in names {
            remove_import_and_dotted_children(&mut frame.map, &name);
            cond_changed |= remove_cond_import_and_dotted_children(&mut frame.cond_imports, &name);
            cond_changed |=
                frame.class_cleared.insert(name.clone()) && frame.class_timeline.is_some();
            frame.shadowed.remove(&name);
            if is_global {
                frame.nonlocals.remove(&name);
                frame.globals.insert(name);
            } else {
                frame.globals.remove(&name);
                frame.nonlocals.insert(name);
            }
        }
        if cond_changed {
            frame.bump_cond_imports_version();
        }
    }
}

fn push_class_delete_events<'tree>(
    local_scopes: &[LocalImportFrame],
    node: Node<'tree>,
    src: &[u8],
    (depth, cond_depth): (usize, usize),
    stack: &mut Vec<DepWalkEvent<'tree>>,
    depth_exceeded: &mut bool,
) {
    enum DelWork<'t> {
        Node(Node<'t>, usize),
        PopAnc,
    }
    let class_frame = visible_class_frame(local_scopes);
    let mut events: Vec<DepWalkEvent<'tree>> = Vec::new();
    let mut work: Vec<DelWork<'tree>> = Vec::new();
    let mut cur = node.walk();
    for child in node.children(&mut cur) {
        if child.kind() != "del" {
            work.push(DelWork::Node(child, depth + 1));
        }
    }
    work.reverse();
    while let Some(entry) = work.pop() {
        let (item, d) = match entry {
            DelWork::PopAnc => {
                events.push(DepWalkEvent::PopAncestor);
                continue;
            }
            DelWork::Node(n, d) => (n, d),
        };
        if d > MAX_AST_DEPTH {
            *depth_exceeded = true;
            continue;
        }
        match item.kind() {
            "identifier" => {
                let name = node_text(item, src).trim();
                let is_outer_ident = class_frame
                    .is_some_and(|f| f.is_class_global(name) || f.is_class_nonlocal(name));
                if is_outer_ident {
                    events.push(DepWalkEvent::Enter(item, d));
                }
                if !name.is_empty() {
                    let ev = if cond_depth == 0 {
                        DepWalkEvent::ApplyPythonClassDel(vec![name.to_owned()])
                    } else {
                        DepWalkEvent::ClearPythonClassOverlays(vec![name.to_owned()])
                    };
                    events.push(ev);
                }
            }
            "parenthesized_expression" | "expression_list" | "tuple" | "list" => {
                events.push(DepWalkEvent::PushAncestor(item));
                work.push(DelWork::PopAnc);
                let start = work.len();
                let mut icur = item.walk();
                for child in item.named_children(&mut icur) {
                    work.push(DelWork::Node(child, d + 1));
                }
                work[start..].reverse();
            }
            _ => events.push(DepWalkEvent::Enter(item, d)),
        }
    }
    for ev in events.into_iter().rev() {
        stack.push(ev);
    }
}

fn handle_class_named_expr<'tree>(
    node: Node<'tree>,
    src: &[u8],
    depth: usize,
    cond_depth: usize,
    stack: &mut Vec<DepWalkEvent<'tree>>,
) -> bool {
    if cond_depth > 0 {
        return false;
    }
    if let Some(n) = node.child_by_field_name("name")
        && n.kind() == "identifier"
    {
        let name = node_text(n, src).trim();
        if !name.is_empty() {
            stack.push(DepWalkEvent::ApplyPythonClassShadow(vec![name.to_owned()]));
            push_children_rev(node, depth + 1, None, stack);
            return true;
        }
    }
    false
}

fn enclosing_python_class_body(mut node: Node<'_>) -> Option<Node<'_>> {
    for _ in 0..MAX_AST_DEPTH {
        let parent = node.parent()?;
        if parent.kind() == "block"
            && parent.parent().is_some_and(|gp| {
                gp.kind() == "class_definition"
                    && gp
                        .child_by_field_name("body")
                        .is_some_and(|b| b.id() == parent.id())
            })
        {
            return Some(parent);
        }
        if matches!(parent.kind(), "function_definition" | "module") {
            return None;
        }
        node = parent;
    }
    None
}

fn has_end_of_class_frame(local_scopes: &[LocalImportFrame], body: Node<'_>) -> bool {
    visible_class_frame(local_scopes).is_some_and(|f| {
        f.class_timeline
            .as_ref()
            .is_some_and(|(_, stop)| *stop == body.end_byte())
    })
}

fn build_lazy_class_frame(
    acc: &mut DepAccum<'_>,
    body: Option<Node<'_>>,
    is_type_alias: bool,
) -> Result<Option<Box<LocalImportFrame>>, ClaimLockError> {
    let Some(body) = body else {
        return Ok(None);
    };
    let src = acc.parsed.source_bytes();
    let timeline = acc
        .parsed
        .get_or_insert_py_class_timeline(body.id(), || build_python_class_timeline(body, src));
    if !is_type_alias {
        let (depth_exceeded, exhausted) = timeline.has_errors_before(body.end_byte());
        check_scope_limits(depth_exceeded, exhausted, acc.target_label)?;
        let visits = if acc.mark_py_class_timeline_charged(body.id()) {
            timeline.prior_charge_units(body.end_byte())
        } else {
            1
        };
        acc.budget.charge_visits(visits, acc.target_label)?;
    }
    Ok(Some(Box::new(LocalImportFrame::for_py_class_timeline(
        timeline,
        body.end_byte(),
        !is_type_alias,
    ))))
}

fn handle_python_class_def_or_alias<'tree>(
    acc: &mut DepAccum<'_>,
    local_scopes: &[LocalImportFrame],
    node: Node<'tree>,
    depth: usize,
    cond_depth: usize,
    stack: &mut Vec<DepWalkEvent<'tree>>,
) -> Result<bool, ClaimLockError> {
    let src = acc.parsed.source_bytes();
    let is_type_alias = node.kind() == "type_alias_statement";
    let encl_body = enclosing_python_class_body(node);
    if is_type_alias && encl_body.is_some_and(|b| has_end_of_class_frame(local_scopes, b)) {
        // `build_python_enclosing_scopes` already pushed `[..., TypeParam, Class(body.end_byte())]`.
        return Ok(false);
    }
    let is_decorated_inner = node
        .parent()
        .is_some_and(|p| p.kind() == "decorated_definition");
    let shadow_name = if cond_depth > 0 || is_decorated_inner {
        None
    } else if is_type_alias {
        extract_python_type_alias_name(node, src)
    } else {
        let target = if node.kind() == "decorated_definition" {
            node.child_by_field_name("definition")
        } else {
            Some(node)
        };
        target
            .and_then(|d| d.child_by_field_name("name"))
            .map(|n| node_text(n, src).trim().to_owned())
            .filter(|s| !s.is_empty())
    };
    let mut tp = HashSet::new();
    let mut has_tp_child = false;
    if node.kind() != "decorated_definition" {
        collect_python_type_param_names(node, src, &mut tp);
        let mut cur = node.walk();
        has_tp_child = node
            .children(&mut cur)
            .any(|c| c.kind() == "type_parameter");
    }
    let lazy_class_body = if is_type_alias || has_tp_child {
        encl_body.filter(|body| !has_end_of_class_frame(local_scopes, *body))
    } else {
        None
    };
    if shadow_name.is_none() && tp.is_empty() && lazy_class_body.is_none() {
        return Ok(false);
    }
    if !is_type_alias && let Some(name) = shadow_name.clone() {
        stack.push(DepWalkEvent::ApplyPythonClassShadow(vec![name]));
    }
    let lazy_frame = build_lazy_class_frame(acc, lazy_class_body, is_type_alias)?;
    if is_type_alias {
        // PEP 695: inside a class-body `type A[T] = ...`, the completed class namespace sits
        // ABOVE `TypeParam` so class bindings shadow `T`, while nested `lambda`/comprehensions
        // mask `Class` and still see `TypeParam`.
        if !tp.is_empty() {
            stack.push(DepWalkEvent::PopLocalScope);
        }
        if lazy_frame.is_some() {
            stack.push(DepWalkEvent::PopLocalScope);
        }
        push_children_rev(node, depth + 1, None, stack);
        if let Some(frame) = lazy_frame {
            stack.push(DepWalkEvent::PushLocalFrame(frame));
        }
        if !tp.is_empty() {
            stack.push(DepWalkEvent::PushLocalFrame(Box::new(
                LocalImportFrame::type_params(tp),
            )));
        }
        if let Some(name) = shadow_name {
            stack.push(DepWalkEvent::ApplyPythonClassShadow(vec![name]));
        }
    } else if tp.is_empty() {
        push_children_rev(node, depth + 1, None, stack);
    } else {
        push_python_type_params_children(node, tp, lazy_frame, depth, stack);
    }
    Ok(true)
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/treesitter/local_scopes_py_class.rs"]
mod tests;
