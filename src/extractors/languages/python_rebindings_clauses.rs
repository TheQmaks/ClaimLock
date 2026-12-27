use tree_sitter::Node;

use super::python_rebindings::{PyRebindStep, PyWalkCtx};
use super::{MAX_AST_DEPTH, node_text};

pub(super) fn step_py_case_pattern<'a, 'tree>(
    node: Node<'tree>,
    owner: Node<'tree>,
    d: usize,
    ctx: &mut PyWalkCtx<'a, '_, 'tree>,
    stack: &mut Vec<PyRebindStep<'a, 'tree>>,
) {
    match node.kind() {
        "dotted_name" => {
            let mut cur = node.walk();
            let mut idents = node
                .named_children(&mut cur)
                .filter(|c| c.kind() == "identifier");
            if let Some(first) = idents.next()
                && idents.next().is_none()
            {
                let name = node_text(first, ctx.src).trim();
                if !name.is_empty() && name != "_" {
                    ctx.push_ident(name, owner);
                }
            }
        }
        "splat_pattern" => {
            let mut cur = node.walk();
            if let Some(id) = node
                .named_children(&mut cur)
                .find(|c| c.kind() == "identifier")
            {
                let name = node_text(id, ctx.src).trim();
                if !name.is_empty() && name != "_" {
                    ctx.push_ident(name, owner);
                }
            }
        }
        "as_pattern" => {
            let mut cur = node.walk();
            let mut children = node
                .named_children(&mut cur)
                .filter(|c| c.kind() != "comment");
            let inner = children.next();
            if let Some(alias) = node
                .child_by_field_name("alias")
                .or_else(|| children.next())
            {
                stack.push(PyRebindStep::Target(alias, owner, d + 1));
            }
            if let Some(inner) = inner {
                stack.push(PyRebindStep::CasePattern(inner, owner, d + 1));
            }
        }
        "class_pattern" | "keyword_pattern" => {
            let start = stack.len();
            let mut cur = node.walk();
            for child in node
                .named_children(&mut cur)
                .filter(|c| c.kind() != "comment")
                .skip(1)
            {
                stack.push(PyRebindStep::CasePattern(child, owner, d + 1));
            }
            stack[start..].reverse();
        }
        "dict_pattern" => {
            let start = stack.len();
            let mut cur = node.walk();
            for child in node.named_children(&mut cur) {
                if matches!(child.kind(), "splat_pattern" | "case_pattern") {
                    stack.push(PyRebindStep::CasePattern(child, owner, d + 1));
                }
            }
            stack[start..].reverse();
        }
        "case_pattern" | "union_pattern" | "list_pattern" | "tuple_pattern" => {
            let start = stack.len();
            let mut cur = node.walk();
            for child in node.named_children(&mut cur) {
                stack.push(PyRebindStep::CasePattern(child, owner, d + 1));
            }
            stack[start..].reverse();
        }
        _ => {}
    }
}

fn collect_py_target_slices<'a>(
    root: Node<'_>,
    src: &'a [u8],
    start_depth: usize,
    out: &mut Vec<&'a str>,
) {
    let mut stack = vec![(root, start_depth)];
    while let Some((node, d)) = stack.pop() {
        if d > MAX_AST_DEPTH {
            continue;
        }
        match node.kind() {
            "identifier" => {
                let name = node_text(node, src).trim();
                if !name.is_empty() {
                    out.push(name);
                }
            }
            "pattern_list"
            | "tuple_pattern"
            | "list_pattern"
            | "tuple"
            | "list"
            | "expression_list"
            | "parenthesized_expression"
            | "list_splat_pattern"
            | "list_splat"
            | "as_pattern_target" => {
                let mut cur = node.walk();
                for child in node.named_children(&mut cur) {
                    stack.push((child, d + 1));
                }
            }
            _ => {}
        }
    }
}

pub(super) fn collect_py_clause_rebindings<'a, 'tree>(
    node: Node<'tree>,
    ctx: &mut PyWalkCtx<'a, '_, 'tree>,
    d: usize,
    stack: &mut Vec<PyRebindStep<'a, 'tree>>,
) {
    match node.kind() {
        "for_statement" => {
            let prev = ctx.in_conditional;
            stack.push(PyRebindStep::SetConditional(prev));
            for field in ["alternative", "body"] {
                if let Some(child) = node.child_by_field_name(field) {
                    stack.push(PyRebindStep::Node(child, d + 1));
                }
            }
            if let Some(left) = node.child_by_field_name("left") {
                stack.push(PyRebindStep::Target(left, node, d + 1));
            }
            stack.push(PyRebindStep::SetConditional(true));
            if let Some(right) = node.child_by_field_name("right") {
                stack.push(PyRebindStep::Node(right, d + 1));
            }
        }
        "delete_statement" => {
            let start = stack.len();
            let mut cur = node.walk();
            for child in node.named_children(&mut cur) {
                stack.push(PyRebindStep::Target(child, node, d + 1));
            }
            stack[start..].reverse();
        }
        "as_pattern" => {
            let mut cur = node.walk();
            let mut children = node
                .named_children(&mut cur)
                .filter(|c| c.kind() != "comment");
            let first = children.next();
            if let Some(alias) = node
                .child_by_field_name("alias")
                .or_else(|| children.next())
            {
                stack.push(PyRebindStep::Target(alias, node, d + 1));
            }
            if let Some(first) = first {
                stack.push(PyRebindStep::Node(first, d + 1));
            }
        }
        "except_clause" | "except_group_clause" => {
            push_except_clause_steps(node, ctx, d, stack);
        }
        "case_clause" => {
            let start = stack.len();
            let mut cur = node.walk();
            for child in node.named_children(&mut cur) {
                if child.kind() == "case_pattern" {
                    stack.push(PyRebindStep::CasePattern(child, node, d + 1));
                } else {
                    stack.push(PyRebindStep::Node(child, d + 1));
                }
            }
            stack[start..].reverse();
        }
        _ => {}
    }
}

fn push_except_clause_steps<'a, 'tree>(
    node: Node<'tree>,
    ctx: &mut PyWalkCtx<'a, '_, 'tree>,
    d: usize,
    stack: &mut Vec<PyRebindStep<'a, 'tree>>,
) {
    let prev = ctx.in_conditional;
    ctx.in_conditional = true;
    let alias = node.child_by_field_name("alias");
    let mut aliases = Vec::new();
    if let Some(a) = alias {
        collect_py_target_slices(a, ctx.src, d + 1, &mut aliases);
    }
    let mut blocks = Vec::new();
    let mut non_blocks = Vec::new();
    let alias_id = alias.map(|n| n.id());
    let mut cur = node.walk();
    for child in node.named_children(&mut cur) {
        if Some(child.id()) == alias_id {
            continue;
        }
        if child.kind() == "as_pattern" {
            if let Some(a) = child.child_by_field_name("alias") {
                collect_py_target_slices(a, ctx.src, d + 1, &mut aliases);
            } else {
                let mut acur = child.walk();
                if let Some(second) = child
                    .named_children(&mut acur)
                    .filter(|c| c.kind() != "comment")
                    .nth(1)
                {
                    collect_py_target_slices(second, ctx.src, d + 1, &mut aliases);
                }
            }
        }
        if child.kind() == "block" {
            blocks.push(child);
        } else {
            non_blocks.push(child);
        }
    }
    stack.push(PyRebindStep::SetConditional(prev));
    if !aliases.is_empty() {
        stack.push(PyRebindStep::PopExceptAliases);
    }
    for b in blocks.into_iter().rev() {
        stack.push(PyRebindStep::Node(b, d + 1));
    }
    if !aliases.is_empty() {
        stack.push(PyRebindStep::EnterExceptAliases(aliases));
    }
    for nb in non_blocks.into_iter().rev() {
        stack.push(PyRebindStep::Node(nb, d + 1));
    }
    if let Some(a) = alias {
        stack.push(PyRebindStep::Target(a, node, d + 1));
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/languages/python_rebindings_clauses.rs"]
mod tests;
