use std::collections::{BTreeMap, BTreeSet, HashSet};

use tree_sitter::Node;

use super::python_bindings::{
    collect_python_as_pattern_names, collect_python_case_pattern_names,
    collect_python_delete_names, collect_python_ident_children, collect_python_param_names,
    collect_python_target_names, extract_python_type_alias_name, insert_non_empty,
    is_python_comprehension_kind,
};
#[cfg(test)]
use super::python_class_scope::extract_python_class_bindings_before;
use super::python_imports::{
    extract_import_from_stmt_multi, extract_import_stmt_multi, is_python_conditional_branch,
};
use super::{ImportBudget, MAX_AST_DEPTH, node_text};

#[derive(Debug, Default)]
pub(crate) struct PythonScopeBindings {
    pub(crate) map: BTreeMap<String, String>,
    pub(crate) cond_imports: BTreeMap<String, BTreeSet<String>>,
    pub(crate) all: BTreeSet<String>,
    pub(crate) shadowed: HashSet<String>,
    pub(crate) globals: HashSet<String>,
    pub(crate) depth_exceeded: bool,
    pub(crate) exhausted: bool,
}

impl PythonScopeBindings {
    pub(crate) fn is_empty(&self) -> bool {
        self.map.is_empty()
            && self.cond_imports.is_empty()
            && self.all.is_empty()
            && self.shadowed.is_empty()
            && self.globals.is_empty()
    }
}

#[derive(Clone, Copy)]
struct FnScopeWalk<'tree> {
    node: Node<'tree>,
    depth: usize,
    in_comp: bool,
    in_cond: bool,
}

fn demote_scope_import_to_cond(
    map: &mut BTreeMap<String, String>,
    cond: &mut BTreeMap<String, BTreeSet<String>>,
    name: &str,
) {
    if name.is_empty() || map.is_empty() {
        return;
    }
    if let Some(val) = map.remove(name) {
        cond.entry(name.to_owned()).or_default().insert(val);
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
            cond.entry(k).or_default().insert(val);
        }
    }
}

/// Extracts imports, `global`/`nonlocal` declarations, and local non-import bindings directly
/// belonging to a single Python function scope (`def` body + parameters).
pub(crate) fn extract_python_scope_bindings(
    scope_node: Node<'_>,
    params_node: Option<Node<'_>>,
    src: &[u8],
) -> PythonScopeBindings {
    let mut out = PythonScopeBindings::default();
    let mut nonlocals = HashSet::new();
    let mut budget = ImportBudget::default();
    if let Some(params) = params_node {
        collect_python_param_names(params, src, &mut out.shadowed);
    }
    let mut stack = vec![FnScopeWalk {
        node: scope_node,
        depth: 0,
        in_comp: false,
        in_cond: false,
    }];
    while let Some(step) = stack.pop() {
        if budget.is_exhausted() {
            break;
        }
        if step.depth >= MAX_AST_DEPTH {
            out.depth_exceeded = true;
            break;
        }
        if step.in_comp {
            visit_python_comp_walrus(step, src, &mut out.shadowed, &mut stack);
            continue;
        }
        visit_python_fn_scope_node(step, src, &mut out, &mut nonlocals, &mut budget, &mut stack);
    }
    for name in out.globals.iter().chain(nonlocals.iter()) {
        out.shadowed.remove(name);
        demote_scope_import_to_cond(&mut out.map, &mut out.cond_imports, name);
    }
    for name in out.map.keys() {
        out.shadowed.remove(name);
    }
    out.exhausted = budget.is_exhausted();
    out
}

fn visit_python_comp_walrus<'tree>(
    step: FnScopeWalk<'tree>,
    src: &[u8],
    shadowed: &mut HashSet<String>,
    stack: &mut Vec<FnScopeWalk<'tree>>,
) {
    let node = step.node;
    if matches!(node.kind(), "function_definition" | "class_definition") {
        return;
    }
    if node.kind() == "lambda" {
        if let Some(params) = node.child_by_field_name("parameters") {
            stack.push(FnScopeWalk {
                node: params,
                depth: step.depth + 1,
                in_comp: true,
                in_cond: step.in_cond,
            });
        }
        return;
    }
    if node.kind() == "named_expression"
        && let Some(n) = node.child_by_field_name("name")
        && n.kind() == "identifier"
    {
        insert_non_empty(node_text(n, src), shadowed);
    }
    push_python_children_if_nonleaf(node, step.depth + 1, true, step.in_cond, stack);
}

fn push_python_decorated_non_body<'tree>(
    step: FnScopeWalk<'tree>,
    src: &[u8],
    shadowed: &mut HashSet<String>,
    stack: &mut Vec<FnScopeWalk<'tree>>,
) {
    let node = step.node;
    if let Some(def) = node.child_by_field_name("definition")
        && let Some(n) = def.child_by_field_name("name")
    {
        insert_non_empty(node_text(n, src), shadowed);
    }
    let start = stack.len();
    let mut cur = node.walk();
    for child in node.children(&mut cur) {
        if child.kind() == "decorator" {
            stack.push(FnScopeWalk {
                node: child,
                depth: step.depth + 1,
                in_comp: false,
                in_cond: step.in_cond,
            });
        } else if matches!(child.kind(), "function_definition" | "class_definition") {
            push_python_non_body_children(child, step.depth + 2, step.in_cond, stack);
        }
    }
    stack[start..].reverse();
}

fn visit_python_fn_scope_node<'tree>(
    step: FnScopeWalk<'tree>,
    src: &[u8],
    out: &mut PythonScopeBindings,
    nonlocals: &mut HashSet<String>,
    budget: &mut ImportBudget,
    stack: &mut Vec<FnScopeWalk<'tree>>,
) {
    let (node, d, in_cond) = (step.node, step.depth, step.in_cond);
    match node.kind() {
        "import_statement" => {
            extract_import_stmt_multi(
                node,
                src,
                &mut out.map,
                Some(&mut out.cond_imports),
                &mut out.all,
                budget,
                in_cond,
            );
        }
        "import_from_statement" | "future_import_statement" => {
            extract_import_from_stmt_multi(
                node,
                src,
                &mut out.map,
                Some(&mut out.cond_imports),
                &mut out.all,
                budget,
                in_cond,
            );
        }
        "global_statement" => collect_python_ident_children(node, src, &mut out.globals),
        "nonlocal_statement" => collect_python_ident_children(node, src, nonlocals),
        "function_definition" | "class_definition" => {
            if let Some(n) = node.child_by_field_name("name") {
                insert_non_empty(node_text(n, src), &mut out.shadowed);
            }
            push_python_non_body_children(node, d + 1, in_cond, stack);
        }
        "decorated_definition" => {
            push_python_decorated_non_body(step, src, &mut out.shadowed, stack);
        }
        "lambda" => {
            if let Some(params) = node.child_by_field_name("parameters") {
                stack.push(FnScopeWalk {
                    node: params,
                    depth: d + 1,
                    in_comp: false,
                    in_cond,
                });
            }
        }
        kind if is_python_comprehension_kind(kind) => {
            push_python_children_if_nonleaf(node, d + 1, true, true, stack);
        }
        "assignment" | "augmented_assignment" | "named_expression" => {
            visit_python_fn_assign_like(
                step,
                src,
                &mut out.shadowed,
                &mut out.depth_exceeded,
                stack,
            );
        }
        "for_statement"
        | "as_pattern"
        | "delete_statement"
        | "type_alias_statement"
        | "except_clause"
        | "except_group_clause"
        | "case_pattern" => {
            visit_python_fn_binding_node(step, src, out, stack);
        }
        "try_statement" => push_python_try_children(node, d, in_cond, stack),
        kind if is_python_conditional_branch(kind) => {
            push_python_children_if_nonleaf(node, d + 1, false, true, stack);
        }
        _ => push_python_children_if_nonleaf(node, d + 1, false, in_cond, stack),
    }
}

fn push_python_try_children<'tree>(
    node: Node<'tree>,
    d: usize,
    in_cond: bool,
    stack: &mut Vec<FnScopeWalk<'tree>>,
) {
    let start = stack.len();
    let mut cur = node.walk();
    for child in node.children(&mut cur) {
        if child.child_count() > 0 {
            let child_cond = if child.kind() == "finally_clause" {
                in_cond
            } else {
                true
            };
            stack.push(FnScopeWalk {
                node: child,
                depth: d + 1,
                in_comp: false,
                in_cond: child_cond,
            });
        }
    }
    stack[start..].reverse();
}

fn visit_python_fn_binding_node<'tree>(
    step: FnScopeWalk<'tree>,
    src: &[u8],
    out: &mut PythonScopeBindings,
    stack: &mut Vec<FnScopeWalk<'tree>>,
) {
    let (node, d, in_cond) = (step.node, step.depth, step.in_cond);
    match node.kind() {
        "for_statement" => {
            if let Some(lhs) = node.child_by_field_name("left") {
                collect_python_target_names(lhs, src, &mut out.shadowed, &mut out.depth_exceeded);
            }
            push_python_children_if_nonleaf(node, d + 1, false, true, stack);
        }
        "as_pattern" => {
            collect_python_as_pattern_names(node, src, &mut out.shadowed, &mut out.depth_exceeded);
            push_python_children_if_nonleaf(node, d + 1, false, in_cond, stack);
        }
        "delete_statement" => {
            for name in collect_python_delete_names(node, src, &mut out.depth_exceeded) {
                out.shadowed.insert(name);
            }
            push_python_children_if_nonleaf(node, d + 1, false, in_cond, stack);
        }
        "type_alias_statement" => {
            if let Some(name) = extract_python_type_alias_name(node, src) {
                out.shadowed.insert(name);
            }
        }
        "except_clause" | "except_group_clause" => {
            if let Some(alias) = node.child_by_field_name("alias") {
                collect_python_target_names(alias, src, &mut out.shadowed, &mut out.depth_exceeded);
            }
            push_python_children_if_nonleaf(node, d + 1, false, true, stack);
        }
        "case_pattern" => {
            collect_python_case_pattern_names(
                node,
                src,
                &mut out.shadowed,
                &mut out.depth_exceeded,
            );
        }
        _ => {}
    }
}

fn visit_python_fn_assign_like<'tree>(
    step: FnScopeWalk<'tree>,
    src: &[u8],
    shadowed: &mut HashSet<String>,
    depth_exceeded: &mut bool,
    stack: &mut Vec<FnScopeWalk<'tree>>,
) {
    let (node, d, in_cond) = (step.node, step.depth, step.in_cond);
    if node.kind() == "assignment" {
        let rhs = node.child_by_field_name("right");
        if let Some(lhs) = node.child_by_field_name("left") {
            if rhs.is_some() {
                collect_python_target_names(lhs, src, shadowed, depth_exceeded);
            } else if lhs.kind() == "identifier" {
                insert_non_empty(node_text(lhs, src), shadowed);
            }
            if lhs.kind() != "identifier" {
                stack.push(FnScopeWalk {
                    node: lhs,
                    depth: d + 1,
                    in_comp: false,
                    in_cond,
                });
            }
        }
        if let Some(rhs) = rhs {
            stack.push(FnScopeWalk {
                node: rhs,
                depth: d + 1,
                in_comp: false,
                in_cond,
            });
        }
        return;
    }
    let (lhs_field, rhs_field) = if node.kind() == "augmented_assignment" {
        ("left", "right")
    } else {
        ("name", "value")
    };
    if let Some(lhs) = node.child_by_field_name(lhs_field) {
        if lhs.kind() == "identifier" {
            insert_non_empty(node_text(lhs, src), shadowed);
        } else if node.kind() == "augmented_assignment" {
            stack.push(FnScopeWalk {
                node: lhs,
                depth: d + 1,
                in_comp: false,
                in_cond,
            });
        }
    }
    if let Some(rhs) = node.child_by_field_name(rhs_field) {
        stack.push(FnScopeWalk {
            node: rhs,
            depth: d + 1,
            in_comp: false,
            in_cond,
        });
    }
}

fn push_python_non_body_children<'tree>(
    node: Node<'tree>,
    next_d: usize,
    in_cond: bool,
    stack: &mut Vec<FnScopeWalk<'tree>>,
) {
    let body_id = node.child_by_field_name("body").map(|b| b.id());
    let start = stack.len();
    let mut cur = node.walk();
    for child in node.children(&mut cur) {
        if Some(child.id()) != body_id && child.child_count() > 0 {
            stack.push(FnScopeWalk {
                node: child,
                depth: next_d,
                in_comp: false,
                in_cond,
            });
        }
    }
    stack[start..].reverse();
}

fn push_python_children_if_nonleaf<'tree>(
    node: Node<'tree>,
    next_d: usize,
    in_comp: bool,
    in_cond: bool,
    stack: &mut Vec<FnScopeWalk<'tree>>,
) {
    if matches!(node.kind(), "comment" | "integer" | "float" | "type") {
        return;
    }
    let start = stack.len();
    let mut cur = node.walk();
    for child in node.children(&mut cur) {
        if child.child_count() > 0 {
            stack.push(FnScopeWalk {
                node: child,
                depth: next_d,
                in_comp,
                in_cond,
            });
        }
    }
    stack[start..].reverse();
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/languages/python_scope.rs"]
mod tests;
