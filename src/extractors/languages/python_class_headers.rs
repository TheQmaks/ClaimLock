use std::collections::HashSet;

use tree_sitter::Node;

use super::python_bindings::{
    collect_python_as_pattern_names_at, collect_python_case_pattern_names_at,
    collect_python_target_names_at, collect_python_with_clause_items,
    push_python_cond_expr_children,
};
use super::python_class_scope::TimelineBuilder;
use super::{MAX_AST_DEPTH, node_text};

pub(super) fn apply_python_delete_timeline(
    node: Node<'_>,
    src: &[u8],
    base_depth: usize,
    builder: &mut TimelineBuilder,
) {
    let mut depth_exceeded = false;
    let mut work: Vec<(Node<'_>, usize)> = Vec::new();
    let mut cur = node.walk();
    for child in node.children(&mut cur) {
        if child.kind() != "del" {
            work.push((child, base_depth + 1));
        }
    }
    work.reverse();
    while let Some((item, d)) = work.pop() {
        if d >= MAX_AST_DEPTH {
            depth_exceeded = true;
            continue;
        }
        match item.kind() {
            "identifier" => builder.apply_del(node_text(item, src), item.end_byte()),
            "parenthesized_expression" | "expression_list" | "tuple" | "list" => {
                let start = work.len();
                let mut icur = item.walk();
                for child in item.named_children(&mut icur) {
                    work.push((child, d + 1));
                }
                work[start..].reverse();
            }
            _ => {
                let mut walrus = Vec::new();
                collect_python_header_walrus_events(item, src, d, &mut walrus, &mut depth_exceeded);
                for (name, end_byte) in walrus {
                    builder.apply_shadow(&name, end_byte);
                }
            }
        }
    }
    if depth_exceeded {
        builder.mark_depth_exceeded(node.start_byte());
    }
}

pub(super) fn apply_python_decorated_def_timeline(
    node: Node<'_>,
    src: &[u8],
    base_depth: usize,
    builder: &mut TimelineBuilder,
) {
    let mut depth_exceeded = false;
    let mut cur = node.walk();
    for child in node.children(&mut cur) {
        if child.kind() == "decorator" {
            let mut walrus = Vec::new();
            collect_python_header_walrus_events(
                child,
                src,
                base_depth + 1,
                &mut walrus,
                &mut depth_exceeded,
            );
            for (name, end_byte) in walrus {
                builder.apply_shadow(&name, end_byte);
            }
        } else if matches!(child.kind(), "function_definition" | "class_definition") {
            apply_python_def_header_walrus_events(child, src, base_depth + 1, builder);
        }
    }
    if depth_exceeded {
        builder.mark_depth_exceeded(node.start_byte());
    }
    if let Some(def) = node.child_by_field_name("definition")
        && let Some(n) = def.child_by_field_name("name")
    {
        builder.apply_shadow(node_text(n, src), node.end_byte());
    }
}

pub(super) fn apply_python_def_header_walrus_events(
    def: Node<'_>,
    src: &[u8],
    base_depth: usize,
    builder: &mut TimelineBuilder,
) {
    let body_id = def.child_by_field_name("body").map(|b| b.id());
    let (mut walrus, mut depth_exceeded) = (Vec::new(), false);
    let mut cur = def.walk();
    for child in def.children(&mut cur) {
        if Some(child.id()) != body_id {
            collect_python_header_walrus_events(
                child,
                src,
                base_depth + 1,
                &mut walrus,
                &mut depth_exceeded,
            );
        }
    }
    if depth_exceeded {
        builder.mark_depth_exceeded(def.start_byte());
    }
    for (name, end_byte) in walrus {
        builder.apply_shadow(&name, end_byte);
    }
}

pub(super) fn collect_python_header_walrus_events(
    root: Node<'_>,
    src: &[u8],
    base_depth: usize,
    out: &mut Vec<(String, usize)>,
    depth_exceeded: &mut bool,
) {
    let mut stack = vec![(root, base_depth, false)];
    while let Some((node, d, in_cond)) = stack.pop() {
        if d >= MAX_AST_DEPTH {
            *depth_exceeded = true;
            continue;
        }
        if matches!(
            node.kind(),
            "block" | "function_definition" | "class_definition"
        ) {
            continue;
        }
        if node.kind() == "lambda" {
            if let Some(params) = node.child_by_field_name("parameters") {
                stack.push((params, d + 1, in_cond));
            }
            continue;
        }
        if push_python_cond_expr_children(node, d, in_cond, &mut stack) {
            continue;
        }
        if !in_cond
            && node.kind() == "named_expression"
            && let Some(n) = node.child_by_field_name("name")
            && n.kind() == "identifier"
        {
            let name = node_text(n, src).trim();
            if !name.is_empty() {
                out.push((name.to_owned(), node.end_byte()));
            }
        }
        let start = stack.len();
        let mut cur = node.walk();
        for c in node.children(&mut cur) {
            if c.child_count() > 0 {
                stack.push((c, d + 1, in_cond));
            }
        }
        stack[start..].reverse();
    }
}

pub(super) fn apply_python_control_header_timeline_events(
    node: Node<'_>,
    src: &[u8],
    base_depth: usize,
    builder: &mut TimelineBuilder,
) -> Vec<String> {
    let mut events: Vec<(String, usize)> = Vec::new();
    let mut except_aliases: Vec<String> = Vec::new();
    let mut depth_exceeded = false;
    match node.kind() {
        "if_statement" | "elif_clause" | "while_statement" => {
            if let Some(cond) = node.child_by_field_name("condition") {
                collect_python_header_walrus_events(
                    cond,
                    src,
                    base_depth + 1,
                    &mut events,
                    &mut depth_exceeded,
                );
            }
        }
        "match_statement" => {
            if let Some(subj) = node.child_by_field_name("subject") {
                collect_python_header_walrus_events(
                    subj,
                    src,
                    base_depth + 1,
                    &mut events,
                    &mut depth_exceeded,
                );
            }
        }
        "for_statement" => {
            apply_python_for_header_timeline(
                node,
                src,
                base_depth,
                &mut events,
                &mut depth_exceeded,
            );
        }
        "except_clause" | "except_group_clause" => {
            apply_python_except_header_timeline(
                node,
                src,
                base_depth,
                &mut except_aliases,
                &mut depth_exceeded,
            );
        }
        "with_statement" => {
            apply_python_with_header_timeline(
                node,
                src,
                base_depth,
                &mut events,
                &mut depth_exceeded,
            );
        }
        "case_clause" => {
            apply_python_case_header_timeline(
                node,
                src,
                base_depth,
                &mut events,
                &mut depth_exceeded,
            );
        }
        _ => {}
    }
    if depth_exceeded {
        builder.mark_depth_exceeded(node.start_byte());
    }
    for (name, effective_byte) in events {
        builder.apply_shadow(&name, effective_byte);
    }
    except_aliases
}

fn apply_python_for_header_timeline(
    node: Node<'_>,
    src: &[u8],
    base_depth: usize,
    events: &mut Vec<(String, usize)>,
    depth_exceeded: &mut bool,
) {
    // Only the iterable (`right`) runs unconditionally; `left` may execute 0 times.
    if let Some(lhs) = node.child_by_field_name("left") {
        let mut discarded = Vec::new();
        collect_python_header_walrus_events(
            lhs,
            src,
            base_depth + 1,
            &mut discarded,
            depth_exceeded,
        );
        let mut targets = HashSet::new();
        collect_python_target_names_at(lhs, src, base_depth + 1, &mut targets, depth_exceeded);
    }
    if let Some(rhs) = node.child_by_field_name("right") {
        collect_python_header_walrus_events(rhs, src, base_depth + 1, events, depth_exceeded);
    }
}

fn apply_python_case_header_timeline(
    node: Node<'_>,
    src: &[u8],
    base_depth: usize,
    events: &mut Vec<(String, usize)>,
    depth_exceeded: &mut bool,
) {
    let mut cur = node.walk();
    for c in node.children(&mut cur) {
        if c.kind() == "case_pattern" {
            let mut pats = HashSet::new();
            collect_python_case_pattern_names_at(c, src, base_depth + 1, &mut pats, depth_exceeded);
        }
    }
    if let Some(guard) = node.child_by_field_name("guard") {
        collect_python_header_walrus_events(guard, src, base_depth + 1, events, depth_exceeded);
    }
}

fn apply_python_except_header_timeline(
    node: Node<'_>,
    src: &[u8],
    base_depth: usize,
    aliases_out: &mut Vec<String>,
    depth_exceeded: &mut bool,
) {
    let mut discarded = Vec::new();
    collect_python_header_walrus_events(node, src, base_depth, &mut discarded, depth_exceeded);
    let mut aliases = HashSet::new();
    if let Some(alias) = node.child_by_field_name("alias") {
        collect_python_target_names_at(alias, src, base_depth + 1, &mut aliases, depth_exceeded);
    }
    let mut cur = node.walk();
    for c in node.children(&mut cur) {
        if c.kind() == "as_pattern" {
            collect_python_as_pattern_names_at(
                c,
                src,
                base_depth + 1,
                &mut aliases,
                depth_exceeded,
            );
        }
    }
    aliases_out.extend(aliases);
}

fn apply_python_with_header_timeline(
    node: Node<'_>,
    src: &[u8],
    base_depth: usize,
    events: &mut Vec<(String, usize)>,
    depth_exceeded: &mut bool,
) {
    let mut cur = node.walk();
    for c in node.children(&mut cur) {
        if c.kind() != "with_clause" {
            continue;
        }
        let items = collect_python_with_clause_items(c, base_depth + 1, depth_exceeded);
        for (idx, (item, item_d)) in items.into_iter().enumerate() {
            let mut walrus = Vec::new();
            collect_python_header_walrus_events(item, src, item_d, &mut walrus, depth_exceeded);
            let mut as_names = HashSet::new();
            if item.kind() == "as_pattern" {
                collect_python_as_pattern_names_at(
                    item,
                    src,
                    item_d,
                    &mut as_names,
                    depth_exceeded,
                );
            }
            // Only the 1st context manager runs before any active `__exit__` can suppress errors.
            if idx == 0 {
                let eff_byte = item.end_byte();
                for (name, _) in walrus {
                    events.push((name, eff_byte));
                }
                for name in as_names {
                    events.push((name, eff_byte));
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/languages/python_class_headers.rs"]
mod tests;
