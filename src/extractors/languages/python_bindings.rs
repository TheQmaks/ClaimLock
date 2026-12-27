use std::collections::HashSet;

use tree_sitter::Node;

use super::{MAX_AST_DEPTH, node_text};

pub(crate) fn extract_python_type_alias_name(stmt: Node<'_>, src: &[u8]) -> Option<String> {
    let left = stmt.child_by_field_name("left")?;
    let mut cur = left;
    for _ in 0..4 {
        match cur.kind() {
            "identifier" => {
                let s = node_text(cur, src).trim();
                return (!s.is_empty()).then(|| s.to_owned());
            }
            "type" | "generic_type" => {
                let mut c = cur.walk();
                cur = cur.named_children(&mut c).find(|n| n.kind() != "comment")?;
            }
            _ => return None,
        }
    }
    None
}

pub(crate) fn collect_python_type_param_names(
    owner: Node<'_>,
    src: &[u8],
    out: &mut HashSet<String>,
) {
    let mut cur = owner.walk();
    let mut tp_list = owner
        .children(&mut cur)
        .find(|c| c.kind() == "type_parameter");
    if tp_list.is_none()
        && owner.kind() == "type_alias_statement"
        && let Some(left) = owner.child_by_field_name("left")
    {
        let mut lcur = left.walk();
        if let Some(generic) = left
            .named_children(&mut lcur)
            .find(|c| c.kind() == "generic_type")
        {
            let mut gcur = generic.walk();
            tp_list = generic
                .children(&mut gcur)
                .find(|c| c.kind() == "type_parameter");
        }
    }
    let Some(tp_node) = tp_list else {
        return;
    };
    let mut tcur = tp_node.walk();
    for param in tp_node.named_children(&mut tcur) {
        let mut stack = vec![param];
        while let Some(n) = stack.pop() {
            match n.kind() {
                "identifier" => {
                    insert_non_empty(node_text(n, src), out);
                    break;
                }
                "type"
                | "splat_type"
                | "constrained_type"
                | "generic_type"
                | "list_splat_pattern"
                | "dictionary_splat_pattern" => {
                    let mut ncur = n.walk();
                    if let Some(first) = n.named_children(&mut ncur).find(|c| c.kind() != "comment")
                    {
                        stack.push(first);
                    }
                }
                _ => {}
            }
        }
    }
}

pub(crate) fn collect_python_param_names(params: Node<'_>, src: &[u8], out: &mut HashSet<String>) {
    let mut cur = params.walk();
    for param in params.named_children(&mut cur) {
        let name_node = match param.kind() {
            "identifier" => Some(param),
            "default_parameter" | "typed_default_parameter" => param.child_by_field_name("name"),
            "typed_parameter" | "list_splat_pattern" | "dictionary_splat_pattern" => {
                let mut pcur = param.walk();
                param
                    .named_children(&mut pcur)
                    .find_map(|c| match c.kind() {
                        "identifier" => Some(c),
                        "list_splat_pattern" | "dictionary_splat_pattern" => {
                            let mut scur = c.walk();
                            c.named_children(&mut scur)
                                .find(|id| id.kind() == "identifier")
                        }
                        _ => None,
                    })
            }
            _ => None,
        };
        if let Some(n) = name_node {
            insert_non_empty(node_text(n, src), out);
        }
    }
}

pub(crate) fn collect_python_target_names(
    root: Node<'_>,
    src: &[u8],
    out: &mut HashSet<String>,
    depth_exceeded: &mut bool,
) {
    collect_python_target_names_at(root, src, 0, out, depth_exceeded);
}

pub(crate) fn collect_python_target_names_at(
    root: Node<'_>,
    src: &[u8],
    start_depth: usize,
    out: &mut HashSet<String>,
    depth_exceeded: &mut bool,
) {
    let mut stack = vec![(root, start_depth)];
    while let Some((node, d)) = stack.pop() {
        if d >= MAX_AST_DEPTH {
            *depth_exceeded = true;
            continue;
        }
        match node.kind() {
            "identifier" => insert_non_empty(node_text(node, src), out),
            "pattern_list"
            | "tuple_pattern"
            | "list_pattern"
            | "list_splat_pattern"
            | "as_pattern_target"
            | "tuple"
            | "list"
            | "parenthesized_expression"
            | "list_splat" => {
                let mut cur = node.walk();
                for c in node.named_children(&mut cur) {
                    stack.push((c, d + 1));
                }
            }
            _ => {}
        }
    }
}

pub(crate) fn collect_python_lambda_walrus_names(
    body: Node<'_>,
    src: &[u8],
    out: &mut HashSet<String>,
) {
    let mut stack = vec![(body, 0usize)];
    while let Some((node, d)) = stack.pop() {
        if d >= MAX_AST_DEPTH {
            continue;
        }
        match node.kind() {
            "function_definition"
            | "class_definition"
            | "comment"
            | "integer"
            | "float"
            | "type" => {}
            "lambda" => {
                if let Some(params) = node.child_by_field_name("parameters") {
                    stack.push((params, d + 1));
                }
            }
            "named_expression" => {
                if let Some(n) = node.child_by_field_name("name")
                    && n.kind() == "identifier"
                {
                    insert_non_empty(node_text(n, src), out);
                }
                if let Some(val) = node.child_by_field_name("value") {
                    stack.push((val, d + 1));
                }
            }
            _ => {
                let mut cur = node.walk();
                for c in node.children(&mut cur) {
                    if c.child_count() > 0 {
                        stack.push((c, d + 1));
                    }
                }
            }
        }
    }
}

pub(crate) fn is_python_comprehension_kind(kind: &str) -> bool {
    matches!(
        kind,
        "list_comprehension"
            | "set_comprehension"
            | "dictionary_comprehension"
            | "generator_expression"
    )
}

pub(crate) fn first_python_comp_iter(comp: Node<'_>) -> Option<(usize, Node<'_>)> {
    let mut cur = comp.walk();
    let first_for = comp
        .children(&mut cur)
        .find(|c| c.kind() == "for_in_clause")?;
    let right = first_for.child_by_field_name("right")?;
    Some((first_for.id(), right))
}

pub(crate) fn collect_python_with_clause_items<'tree>(
    clause: Node<'tree>,
    base_depth: usize,
    depth_exceeded: &mut bool,
) -> Vec<(Node<'tree>, usize)> {
    let mut out = Vec::new();
    let mut stack = vec![(clause, base_depth)];
    while let Some((node, d)) = stack.pop() {
        if d >= MAX_AST_DEPTH {
            *depth_exceeded = true;
            continue;
        }
        match node.kind() {
            "with_clause"
            | "with_item"
            | "parenthesized_expression"
            | "tuple"
            | "expression_list" => {
                let start = stack.len();
                let mut cur = node.walk();
                for child in node.named_children(&mut cur) {
                    if child.kind() != "comment" {
                        stack.push((child, d + 1));
                    }
                }
                stack[start..].reverse();
            }
            _ => out.push((node, d)),
        }
    }
    out
}

pub(super) fn push_python_cond_expr_children<'tree>(
    node: Node<'tree>,
    d: usize,
    in_cond: bool,
    stack: &mut Vec<(Node<'tree>, usize, bool)>,
) -> bool {
    match node.kind() {
        "boolean_operator" => {
            if let Some(right) = node.child_by_field_name("right") {
                stack.push((right, d + 1, true));
            }
            if let Some(left) = node.child_by_field_name("left") {
                stack.push((left, d + 1, in_cond));
            }
            true
        }
        "conditional_expression" => {
            let mut cur = node.walk();
            let exprs: Vec<Node<'tree>> = node
                .named_children(&mut cur)
                .filter(|c| c.kind() != "comment")
                .collect();
            if exprs.len() == 3 {
                stack.push((exprs[2], d + 1, true));
                stack.push((exprs[0], d + 1, true));
                stack.push((exprs[1], d + 1, in_cond));
            } else {
                for child in exprs.into_iter().rev() {
                    stack.push((child, d + 1, true));
                }
            }
            true
        }
        "comparison_operator" | "assert_statement" => {
            let uncond_count = if node.kind() == "comparison_operator" {
                2usize
            } else {
                1usize
            };
            let start = stack.len();
            let mut cur = node.walk();
            let mut expr_idx = 0usize;
            for child in node.named_children(&mut cur) {
                if child.kind() == "comment" {
                    continue;
                }
                stack.push((child, d + 1, in_cond || expr_idx >= uncond_count));
                expr_idx += 1;
            }
            stack[start..].reverse();
            true
        }
        kind if is_python_comprehension_kind(kind) => {
            push_python_comp_children(node, d, in_cond, stack);
            true
        }
        _ => false,
    }
}

fn push_python_comp_children<'tree>(
    node: Node<'tree>,
    d: usize,
    in_cond: bool,
    stack: &mut Vec<(Node<'tree>, usize, bool)>,
) {
    let first = first_python_comp_iter(node);
    let start = stack.len();
    let mut cur = node.walk();
    for child in node.children(&mut cur) {
        if first.is_some_and(|(fid, _)| fid == child.id()) {
            let mut fcur = child.walk();
            for sub in child.children(&mut fcur) {
                if first.is_none_or(|(_, r)| r.id() != sub.id()) && sub.child_count() > 0 {
                    stack.push((sub, d + 2, true));
                }
            }
        } else if child.child_count() > 0 {
            stack.push((child, d + 1, true));
        }
    }
    stack[start..].reverse();
    if let Some((_, right)) = first {
        stack.push((right, d + 2, in_cond));
    }
}

#[cfg(test)]
pub(crate) fn collect_python_stmt_bindings(
    stmt: Node<'_>,
    src: &[u8],
    out: &mut HashSet<String>,
    depth_exceeded: &mut bool,
) {
    collect_python_stmt_bindings_at(stmt, src, 0, out, depth_exceeded);
}

pub(crate) fn collect_python_stmt_bindings_at(
    stmt: Node<'_>,
    src: &[u8],
    base_depth: usize,
    out: &mut HashSet<String>,
    depth_exceeded: &mut bool,
) {
    let mut stack = vec![(stmt, base_depth, false)];
    while let Some((node, d, in_cond)) = stack.pop() {
        if d >= MAX_AST_DEPTH {
            *depth_exceeded = true;
            continue;
        }
        if push_python_cond_expr_children(node, d, in_cond, &mut stack) {
            continue;
        }
        match node.kind() {
            "function_definition" | "class_definition" => {}
            "lambda" => {
                if let Some(params) = node.child_by_field_name("parameters") {
                    stack.push((params, d + 1, in_cond));
                }
            }
            "assignment" => {
                // Annotation-only `foo: int` in a class body does not bind `foo` in the class dict,
                // but a non-identifier LHS like `a[b := 0]: int` still evaluates walrus expressions.
                let rhs = node.child_by_field_name("right");
                if let Some(lhs) = node.child_by_field_name("left") {
                    if rhs.is_some() && !in_cond {
                        collect_python_target_names_at(lhs, src, d + 1, out, depth_exceeded);
                    }
                    if lhs.kind() != "identifier" {
                        stack.push((lhs, d + 1, in_cond));
                    }
                }
                if let Some(ty) = node.child_by_field_name("type") {
                    stack.push((ty, d + 1, in_cond));
                }
                if let Some(rhs) = rhs {
                    stack.push((rhs, d + 1, in_cond));
                }
            }
            "augmented_assignment" => {
                if let Some(lhs) = node.child_by_field_name("left") {
                    if lhs.kind() == "identifier" {
                        if !in_cond {
                            insert_non_empty(node_text(lhs, src), out);
                        }
                    } else {
                        stack.push((lhs, d + 1, in_cond));
                    }
                }
                if let Some(rhs) = node.child_by_field_name("right") {
                    stack.push((rhs, d + 1, in_cond));
                }
            }
            "named_expression" => {
                if !in_cond
                    && let Some(n) = node.child_by_field_name("name")
                    && n.kind() == "identifier"
                {
                    insert_non_empty(node_text(n, src), out);
                }
                if let Some(val) = node.child_by_field_name("value") {
                    stack.push((val, d + 1, in_cond));
                }
            }
            _ => {
                let mut cur = node.walk();
                for c in node.children(&mut cur) {
                    if c.child_count() > 0 {
                        stack.push((c, d + 1, in_cond));
                    }
                }
            }
        }
    }
}

pub(crate) fn collect_python_delete_names(
    del_stmt: Node<'_>,
    src: &[u8],
    depth_exceeded: &mut bool,
) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![(del_stmt, 0usize)];
    while let Some((node, d)) = stack.pop() {
        if d >= MAX_AST_DEPTH {
            *depth_exceeded = true;
            continue;
        }
        match node.kind() {
            "identifier" => {
                let t = node_text(node, src).trim();
                if !t.is_empty() {
                    out.push(t.to_owned());
                }
            }
            "delete_statement"
            | "expression_list"
            | "tuple"
            | "list"
            | "parenthesized_expression" => {
                let mut cur = node.walk();
                for c in node.named_children(&mut cur) {
                    stack.push((c, d + 1));
                }
            }
            _ => {}
        }
    }
    out
}

pub(crate) fn collect_python_ident_children(stmt: Node<'_>, src: &[u8], out: &mut HashSet<String>) {
    let mut cur = stmt.walk();
    for c in stmt.named_children(&mut cur) {
        if c.kind() == "identifier" {
            insert_non_empty(node_text(c, src), out);
        }
    }
}

pub(crate) fn collect_python_comp_target_names(
    comp: Node<'_>,
    src: &[u8],
    out: &mut HashSet<String>,
) {
    let mut ignored = false;
    let mut cur = comp.walk();
    for child in comp.children(&mut cur) {
        if child.kind() == "for_in_clause"
            && let Some(lhs) = child.child_by_field_name("left")
        {
            collect_python_target_names(lhs, src, out, &mut ignored);
        }
    }
}

pub(crate) fn collect_python_as_pattern_names(
    node: Node<'_>,
    src: &[u8],
    out: &mut HashSet<String>,
    depth_exceeded: &mut bool,
) {
    collect_python_as_pattern_names_at(node, src, 0, out, depth_exceeded);
}

pub(crate) fn collect_python_as_pattern_names_at(
    node: Node<'_>,
    src: &[u8],
    base_depth: usize,
    out: &mut HashSet<String>,
    depth_exceeded: &mut bool,
) {
    if let Some(alias) = node.child_by_field_name("alias") {
        collect_python_target_names_at(alias, src, base_depth + 1, out, depth_exceeded);
        return;
    }
    let mut cur = node.walk();
    let mut iter = node
        .named_children(&mut cur)
        .filter(|c| c.kind() != "comment");
    let _first = iter.next();
    if let Some(second) = iter.next() {
        collect_python_target_names_at(second, src, base_depth + 1, out, depth_exceeded);
    }
}

pub(crate) fn collect_python_case_pattern_names(
    root: Node<'_>,
    src: &[u8],
    out: &mut HashSet<String>,
    depth_exceeded: &mut bool,
) {
    collect_python_case_pattern_names_at(root, src, 0, out, depth_exceeded);
}

pub(crate) fn collect_python_case_pattern_names_at(
    root: Node<'_>,
    src: &[u8],
    base_depth: usize,
    out: &mut HashSet<String>,
    depth_exceeded: &mut bool,
) {
    let mut stack = vec![(root, None, base_depth)];
    while let Some((node, parent_kind, d)) = stack.pop() {
        if d >= MAX_AST_DEPTH {
            *depth_exceeded = true;
            continue;
        }
        match node.kind() {
            "as_pattern" => {
                collect_python_as_pattern_names_at(node, src, d, out, depth_exceeded);
                let mut cur = node.walk();
                if let Some(first) = node
                    .named_children(&mut cur)
                    .find(|c| c.kind() != "comment")
                {
                    stack.push((first, Some(node.kind()), d + 1));
                }
            }
            "splat_pattern" => collect_python_ident_children(node, src, out),
            "dotted_name" => {
                let mut cur = node.walk();
                let mut idents = node
                    .named_children(&mut cur)
                    .filter(|c| c.kind() != "comment");
                if let (Some(first), None) = (idents.next(), idents.next())
                    && first.kind() == "identifier"
                    && parent_kind
                        .or_else(|| node.parent().map(|p| p.kind()))
                        .is_some_and(|kind| {
                            matches!(
                                kind,
                                "case_pattern"
                                    | "union_pattern"
                                    | "keyword_pattern"
                                    | "list_pattern"
                                    | "tuple_pattern"
                            )
                        })
                {
                    let name = node_text(first, src).trim();
                    if !name.is_empty() && name != "_" {
                        out.insert(name.to_owned());
                    }
                }
            }
            "class_pattern" => {
                let mut cur = node.walk();
                for c in node.named_children(&mut cur) {
                    if c.kind() != "dotted_name" {
                        stack.push((c, Some(node.kind()), d + 1));
                    }
                }
            }
            _ => {
                let mut cur = node.walk();
                for c in node.named_children(&mut cur) {
                    stack.push((c, Some(node.kind()), d + 1));
                }
            }
        }
    }
}

pub(super) fn insert_non_empty(raw: &str, out: &mut HashSet<String>) {
    let t = raw.trim();
    if !t.is_empty() {
        out.insert(t.to_owned());
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/languages/python_bindings.rs"]
mod tests;
