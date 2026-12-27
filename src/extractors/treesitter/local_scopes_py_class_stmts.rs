use std::collections::HashSet;

use tree_sitter::Node;

use crate::extractors::languages::{
    MAX_AST_DEPTH, collect_python_as_pattern_names_at, collect_python_case_pattern_names_at,
    collect_python_target_names_at, node_text,
};

fn push_with_ancestors<'tree>(
    stack: &mut Vec<DepWalkEvent<'tree>>,
    ancs: &[Node<'tree>],
    event: DepWalkEvent<'tree>,
) {
    for &anc in ancs {
        stack.push(DepWalkEvent::PushAncestor(anc));
    }
    stack.push(event);
    for _ in ancs {
        stack.push(DepWalkEvent::PopAncestor);
    }
}

fn collect_with_items_with_ancestors<'tree>(
    clause: Node<'tree>,
    base_depth: usize,
    depth_exceeded: &mut bool,
) -> Vec<(Node<'tree>, usize, Vec<Node<'tree>>)> {
    let mut out = Vec::new();
    let mut stack = vec![(clause, base_depth, Vec::new())];
    while let Some((node, d, ancs)) = stack.pop() {
        if d >= MAX_AST_DEPTH {
            *depth_exceeded = true;
            continue;
        }
        if matches!(
            node.kind(),
            "with_clause" | "with_item" | "parenthesized_expression" | "tuple" | "expression_list"
        ) {
            let mut next_ancs = ancs;
            next_ancs.push(node);
            let start = stack.len();
            let mut cur = node.walk();
            for child in node.named_children(&mut cur) {
                if child.kind() != "comment" {
                    stack.push((child, d + 1, next_ancs.clone()));
                }
            }
            stack[start..].reverse();
        } else {
            out.push((node, d, ancs));
        }
    }
    out
}

use super::deps::DepWalkEvent;
use super::local_scopes::{LocalImportFrame, visible_class_frame};

pub(super) fn push_class_control_flow<'tree>(
    node: Node<'tree>,
    depth: usize,
    cond_depth: usize,
    stack: &mut Vec<DepWalkEvent<'tree>>,
) {
    let uncond: Vec<usize> = match node.kind() {
        "if_statement" | "while_statement" => node
            .child_by_field_name("condition")
            .into_iter()
            .map(|c| c.id())
            .collect(),
        "for_statement" => node
            .child_by_field_name("right")
            .into_iter()
            .map(|c| c.id())
            .collect(),
        "match_statement" => node
            .child_by_field_name("subject")
            .into_iter()
            .map(|c| c.id())
            .collect(),
        _ => {
            let mut cur = node.walk();
            node.children(&mut cur)
                .filter(|c| c.kind() == "finally_clause")
                .map(|c| c.id())
                .collect()
        }
    };
    push_class_children_with_cond(node, depth, cond_depth, &uncond, stack);
}

pub(super) fn push_class_children_with_cond<'tree>(
    node: Node<'tree>,
    depth: usize,
    prev_cond: usize,
    uncond_child_ids: &[usize],
    stack: &mut Vec<DepWalkEvent<'tree>>,
) {
    let start = stack.len();
    let mut cur = node.walk();
    for child in node.children(&mut cur) {
        if !child.is_named() {
            continue;
        }
        if uncond_child_ids.contains(&child.id()) {
            stack.push(DepWalkEvent::Enter(child, depth + 1));
        } else {
            stack.push(DepWalkEvent::SetPythonClassCond(prev_cond + 1));
            stack.push(DepWalkEvent::Enter(child, depth + 1));
            stack.push(DepWalkEvent::SetPythonClassCond(prev_cond));
        }
    }
    stack[start..].reverse();
}

pub(super) fn handle_class_short_circuit<'tree>(
    node: Node<'tree>,
    depth: usize,
    cond_depth: usize,
    stack: &mut Vec<DepWalkEvent<'tree>>,
) -> bool {
    match node.kind() {
        "boolean_operator" => {
            let uncond: Vec<usize> = node
                .child_by_field_name("left")
                .into_iter()
                .map(|c| c.id())
                .collect();
            push_class_children_with_cond(node, depth, cond_depth, &uncond, stack);
            true
        }
        "conditional_expression" => {
            let mut cur = node.walk();
            let exprs: Vec<Node<'tree>> = node
                .named_children(&mut cur)
                .filter(|c| c.kind() != "comment")
                .collect();
            let start = stack.len();
            if exprs.len() == 3 {
                // Python evaluates `condition` first (unconditionally), then the chosen branch.
                stack.push(DepWalkEvent::Enter(exprs[1], depth + 1));
                stack.push(DepWalkEvent::SetPythonClassCond(cond_depth + 1));
                stack.push(DepWalkEvent::Enter(exprs[0], depth + 1));
                stack.push(DepWalkEvent::Enter(exprs[2], depth + 1));
                stack.push(DepWalkEvent::SetPythonClassCond(cond_depth));
            } else {
                stack.push(DepWalkEvent::SetPythonClassCond(cond_depth + 1));
                for expr in exprs {
                    stack.push(DepWalkEvent::Enter(expr, depth + 1));
                }
                stack.push(DepWalkEvent::SetPythonClassCond(cond_depth));
            }
            stack[start..].reverse();
            true
        }
        "comparison_operator" | "assert_statement" => {
            let uncond_count = if node.kind() == "comparison_operator" {
                2usize
            } else {
                1usize
            };
            let mut cur = node.walk();
            let uncond: Vec<usize> = node
                .named_children(&mut cur)
                .filter(|c| c.kind() != "comment")
                .take(uncond_count)
                .map(|c| c.id())
                .collect();
            push_class_children_with_cond(node, depth, cond_depth, &uncond, stack);
            true
        }
        _ => false,
    }
}

pub(super) fn handle_class_assignment<'tree>(
    src: &[u8],
    node: Node<'tree>,
    depth: usize,
    cond_depth: usize,
    stack: &mut Vec<DepWalkEvent<'tree>>,
    depth_exceeded: &mut bool,
) -> bool {
    let mut links = vec![node];
    let mut rhs = node.child_by_field_name("right");
    while let Some(next) = rhs
        && next.kind() == "assignment"
        && depth + links.len() <= MAX_AST_DEPTH
    {
        links.push(next);
        rhs = next.child_by_field_name("right");
    }
    if rhs.is_some_and(|n| n.kind() == "assignment") {
        *depth_exceeded = true;
        return true;
    }
    let tail_rhs = rhs.filter(|n| n.kind() != "assignment");
    let start = stack.len();
    // Python evaluates the RHS once before evaluating and binding assignment targets left-to-right.
    if let Some(tail) = tail_rhs {
        push_with_ancestors(
            stack,
            &links[1..],
            DepWalkEvent::Enter(tail, depth + links.len()),
        );
    }
    for (idx, assign) in links.iter().enumerate() {
        let step_d = depth + idx + 1;
        let extra_anc = &links[1..=idx];
        if let Some(left) = assign.child_by_field_name("left") {
            push_with_ancestors(stack, extra_anc, DepWalkEvent::Enter(left, step_d));
            if cond_depth == 0 && tail_rhs.is_some() {
                let mut bound = HashSet::new();
                collect_python_target_names_at(left, src, step_d, &mut bound, depth_exceeded);
                if !bound.is_empty() {
                    stack.push(DepWalkEvent::ApplyPythonClassShadow(
                        bound.into_iter().collect(),
                    ));
                }
            }
        }
        if let Some(ty) = assign.child_by_field_name("type") {
            push_with_ancestors(stack, extra_anc, DepWalkEvent::Enter(ty, step_d));
        }
    }
    stack[start..].reverse();
    true
}

pub(super) fn handle_class_augmented_assignment<'tree>(
    src: &[u8],
    node: Node<'tree>,
    depth: usize,
    cond_depth: usize,
    stack: &mut Vec<DepWalkEvent<'tree>>,
) -> bool {
    let lhs = node.child_by_field_name("left");
    let rhs = node.child_by_field_name("right");
    let start = stack.len();
    if let Some(left) = lhs {
        stack.push(DepWalkEvent::Enter(left, depth + 1));
    }
    if let Some(right) = rhs {
        stack.push(DepWalkEvent::Enter(right, depth + 1));
    }
    if cond_depth == 0
        && let Some(left) = lhs
        && left.kind() == "identifier"
    {
        let name = node_text(left, src).trim();
        if !name.is_empty() {
            stack.push(DepWalkEvent::ApplyPythonClassShadow(vec![name.to_owned()]));
        }
    }
    stack[start..].reverse();
    true
}

pub(super) fn handle_python_class_with<'tree>(
    local_scopes: &[LocalImportFrame],
    src: &[u8],
    node: Node<'tree>,
    (depth, cond_depth): (usize, usize),
    stack: &mut Vec<DepWalkEvent<'tree>>,
    depth_exceeded: &mut bool,
) -> bool {
    let clause = {
        let mut cur = node.walk();
        node.children(&mut cur).find(|c| c.kind() == "with_clause")
    };
    let Some(clause) = clause else {
        return false;
    };
    let items = collect_with_items_with_ancestors(clause, depth + 1, depth_exceeded);
    let body = node.child_by_field_name("body");
    let class_frame = visible_class_frame(local_scopes);
    let mut overlay_pushed = false;
    let mut raised_cond = false;
    let start = stack.len();
    for (idx, (item, item_d, item_ancs)) in items.into_iter().enumerate() {
        if idx == 1 {
            stack.push(DepWalkEvent::SetPythonClassCond(cond_depth + 1));
            raised_cond = true;
        }
        if item.kind() == "as_pattern" {
            let mut child_ancs = item_ancs;
            child_ancs.push(item);
            let mut acur = item.walk();
            for child in item.named_children(&mut acur) {
                push_with_ancestors(stack, &child_ancs, DepWalkEvent::Enter(child, item_d + 1));
            }
            let mut bound = HashSet::new();
            collect_python_as_pattern_names_at(item, src, item_d, &mut bound, depth_exceeded);
            if idx == 0 && cond_depth == 0 {
                if !bound.is_empty() {
                    stack.push(DepWalkEvent::ApplyPythonClassShadow(
                        bound.into_iter().collect(),
                    ));
                }
            } else {
                if let Some(cf) = class_frame {
                    bound.retain(|n| !cf.is_class_global(n) && !cf.is_class_nonlocal(n));
                }
                if !bound.is_empty() {
                    // Reuse one ClassOverlay frame across all conditional `with` items so wide
                    // `with (cm() as v0, ..., cm() as vW):` clauses stay O(1) stack frames.
                    if overlay_pushed {
                        stack.push(DepWalkEvent::ApplyLocalShadow(bound.into_iter().collect()));
                    } else {
                        stack.push(DepWalkEvent::PushLocalFrame(Box::new(
                            LocalImportFrame::class_overlay(node.id(), bound),
                        )));
                        overlay_pushed = true;
                    }
                }
            }
        } else {
            push_with_ancestors(stack, &item_ancs, DepWalkEvent::Enter(item, item_d));
        }
    }
    if !raised_cond {
        stack.push(DepWalkEvent::SetPythonClassCond(cond_depth + 1));
        raised_cond = true;
    }
    if let Some(body) = body {
        stack.push(DepWalkEvent::Enter(body, depth + 1));
    }
    if overlay_pushed {
        stack.push(DepWalkEvent::PopLocalScope);
    }
    if raised_cond {
        stack.push(DepWalkEvent::SetPythonClassCond(cond_depth));
    }
    stack[start..].reverse();
    true
}

pub(super) fn handle_python_class_except<'tree>(
    src: &[u8],
    node: Node<'tree>,
    depth: usize,
    stack: &mut Vec<DepWalkEvent<'tree>>,
    depth_exceeded: &mut bool,
) -> bool {
    let mut aliases = HashSet::new();
    let mut cur = node.walk();
    for c in node.children(&mut cur) {
        if c.kind() == "as_pattern" {
            collect_python_as_pattern_names_at(c, src, depth + 1, &mut aliases, depth_exceeded);
        }
    }
    if let Some(alias) = node.child_by_field_name("alias") {
        collect_python_target_names_at(alias, src, depth + 1, &mut aliases, depth_exceeded);
    }
    if aliases.is_empty() {
        return false;
    }
    let body_id = {
        let mut bcur = node.walk();
        node.children(&mut bcur)
            .find(|c| c.kind() == "block")
            .map(|b| b.id())
    };
    let start = stack.len();
    let mut child_cur = node.walk();
    for child in node.children(&mut child_cur) {
        if Some(child.id()) == body_id {
            // PEP 3110: handler alias shadows inside the handler via `ClassOverlay`, and exiting
            // runs conditional `del alias` (clearing overlays + unshadowing/demoting `Class`).
            let clear_names: Vec<String> = aliases.iter().cloned().collect();
            let frame = LocalImportFrame::class_overlay(node.id(), aliases.clone());
            stack.push(DepWalkEvent::PushLocalFrame(Box::new(frame)));
            stack.push(DepWalkEvent::Enter(child, depth + 1));
            stack.push(DepWalkEvent::PopLocalScope);
            stack.push(DepWalkEvent::ClearPythonClassOverlays(clear_names));
        } else {
            stack.push(DepWalkEvent::Enter(child, depth + 1));
        }
    }
    stack[start..].reverse();
    true
}

pub(super) fn handle_python_class_case_clause<'tree>(
    local_scopes: &[LocalImportFrame],
    src: &[u8],
    node: Node<'tree>,
    depth: usize,
    stack: &mut Vec<DepWalkEvent<'tree>>,
    depth_exceeded: &mut bool,
) -> bool {
    let mut captures = HashSet::new();
    let mut patterns = Vec::new();
    let mut rest = Vec::new();
    let mut cur = node.walk();
    for child in node.children(&mut cur) {
        if child.kind() == "case_pattern" {
            collect_python_case_pattern_names_at(
                child,
                src,
                depth + 1,
                &mut captures,
                depth_exceeded,
            );
            patterns.push(child);
        } else if child.is_named() {
            rest.push(child);
        }
    }
    if let Some(cf) = visible_class_frame(local_scopes) {
        captures.retain(|name| !cf.is_class_global(name) && !cf.is_class_nonlocal(name));
    }
    if captures.is_empty() || rest.is_empty() {
        return false;
    }
    let start = stack.len();
    for pat in patterns {
        stack.push(DepWalkEvent::Enter(pat, depth + 1));
    }
    stack.push(DepWalkEvent::PushLocalFrame(Box::new(
        LocalImportFrame::class_overlay(node.id(), captures),
    )));
    for child in rest {
        stack.push(DepWalkEvent::Enter(child, depth + 1));
    }
    stack.push(DepWalkEvent::PopLocalScope);
    stack[start..].reverse();
    true
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/treesitter/local_scopes_py_class_stmts.rs"]
mod tests;
