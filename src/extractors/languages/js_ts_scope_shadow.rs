use std::collections::HashSet;

use tree_sitter::Node;

use super::js_ts_decorators::has_js_type_modifier;
use super::js_ts_rebindings::first_non_comment_named_child;
use super::js_ts_scope::{
    collect_js_decl_names, collect_js_fn_param_names, collect_js_pattern_binding_names,
    insert_trimmed, is_js_control_flow_container, is_js_named_decl, js_named_decl_root_node,
    push_js_scope_initial_nodes, unwrap_ts_expr_stmt_module,
};
use super::js_ts_using::{collect_ts_using_assignments, has_js_lexical_for_kind, is_js_var_for_in};
use super::{MAX_AST_DEPTH, node_text};

/// Checks whether a top-level JS/TS `program` declares or imports a binding named `require`,
/// disabling `CommonJS` `require(...)` recognition throughout the file.
pub(crate) fn js_root_shadows_require(root: Node<'_>, src: &[u8]) -> bool {
    js_scope_body_shadows_require(root, true, src)
}

pub(super) fn js_node_shadows_require_with_parent(
    node: Node<'_>,
    parent: Option<Node<'_>>,
    src: &[u8],
) -> bool {
    let mut params = HashSet::new();
    match node.kind() {
        "program" => return js_scope_body_shadows_require(node, true, src),
        "statement_block" => {
            let parent_node = parent.or_else(|| node.parent());
            let is_fn = parent_node.is_some_and(|p| {
                p.kind() == "class_static_block"
                    || (matches!(
                        p.kind(),
                        "function_declaration"
                            | "generator_function_declaration"
                            | "function_expression"
                            | "generator_function"
                            | "arrow_function"
                            | "method_definition"
                            | "internal_module"
                            | "module"
                    ) && p
                        .child_by_field_name("body")
                        .is_some_and(|b| b.id() == node.id()))
            });
            return js_scope_body_shadows_require(node, is_fn, src);
        }
        "switch_body" | "for_statement" => {
            return js_scope_body_shadows_require(node, false, src);
        }
        "for_in_statement" => {
            if has_js_lexical_for_kind(node)
                && let Some(left) = node.child_by_field_name("left")
            {
                collect_js_pattern_binding_names(left, src, &mut params);
            }
        }
        "catch_clause" => {
            if let Some(param) = node.child_by_field_name("parameter") {
                collect_js_pattern_binding_names(param, src, &mut params);
            }
        }
        "function_declaration"
        | "generator_function_declaration"
        | "arrow_function"
        | "method_definition" => collect_js_fn_param_names(node, src, &mut params),
        "function_expression" | "generator_function" => {
            if let Some(n) = node.child_by_field_name("name") {
                insert_trimmed(node_text(n, src), &mut params);
            }
            collect_js_fn_param_names(node, src, &mut params);
        }
        "class" | "class_declaration" | "abstract_class_declaration" => {
            if let Some(n) = node.child_by_field_name("name") {
                insert_trimmed(node_text(n, src), &mut params);
            }
        }
        _ => {}
    }
    params.contains("require")
}

pub(super) fn js_scope_body_shadows_require(
    scope_node: Node<'_>,
    is_fn_body: bool,
    src: &[u8],
) -> bool {
    let mut stack = Vec::new();
    push_js_scope_initial_nodes(scope_node, &mut stack);
    let mut names = HashSet::new();
    while let Some((node, depth)) = stack.pop() {
        if depth >= MAX_AST_DEPTH {
            break;
        }
        if depth == 0 && node.kind() == "import_statement" {
            collect_js_esm_import_locals(node, src, &mut names);
        } else if depth == 0 && node.kind() == "export_statement" {
            if let Some(decl) = node.child_by_field_name("declaration") {
                stack.push((decl, 0));
            }
        } else if depth == 0 && node.kind() == "ambient_declaration" {
            if let Some(decl) = node
                .child_by_field_name("declaration")
                .or_else(|| first_non_comment_named_child(node))
            {
                stack.push((decl, 0));
            }
        } else if depth == 0
            && let Some(inner) = unwrap_ts_expr_stmt_module(node)
        {
            stack.push((inner, 0));
        } else if depth == 0 && is_js_named_decl(node.kind()) {
            if let Some(n) = js_named_decl_root_node(node)
                && node_text(n, src).trim() == "require"
            {
                return true;
            }
        } else if (depth == 0 && matches!(node.kind(), "lexical_declaration" | "using_declaration"))
            || (is_fn_body && node.kind() == "variable_declaration")
        {
            collect_js_decl_names(node, src, &mut names);
        } else if depth == 0 {
            let assigns = collect_ts_using_assignments(node);
            if !assigns.is_empty() {
                for assign in assigns {
                    if let Some(left) = assign.child_by_field_name("left") {
                        collect_js_pattern_binding_names(left, src, &mut names);
                    }
                }
            } else if is_fn_body && is_js_control_flow_container(node.kind()) {
                push_js_require_control_children(node, depth, src, &mut names, &mut stack);
            }
        } else if is_fn_body && is_js_control_flow_container(node.kind()) {
            push_js_require_control_children(node, depth, src, &mut names, &mut stack);
        }
        if names.contains("require") {
            return true;
        }
    }
    false
}

fn push_js_require_control_children<'tree>(
    node: Node<'tree>,
    depth: usize,
    src: &[u8],
    names: &mut HashSet<String>,
    stack: &mut Vec<(Node<'tree>, usize)>,
) {
    if is_js_var_for_in(node)
        && let Some(left) = node.child_by_field_name("left")
    {
        collect_js_pattern_binding_names(left, src, names);
    }
    let start = stack.len();
    let mut cur = node.walk();
    stack.extend(node.children(&mut cur).map(|c| (c, depth + 1)));
    stack[start..].reverse();
}

fn collect_js_esm_import_locals(stmt: Node<'_>, src: &[u8], out: &mut HashSet<String>) {
    if has_js_type_modifier(stmt) {
        return;
    }
    let mut stack = vec![stmt];
    while let Some(node) = stack.pop() {
        match node.kind() {
            "import_specifier" => {
                if !has_js_type_modifier(node)
                    && let Some(local) = node
                        .child_by_field_name("alias")
                        .or_else(|| node.child_by_field_name("name"))
                {
                    insert_trimmed(node_text(local, src), out);
                }
            }
            "namespace_import" | "import_require_clause" => {
                let mut cur = node.walk();
                for sub in node.children(&mut cur) {
                    if sub.kind() == "identifier" {
                        insert_trimmed(node_text(sub, src), out);
                    }
                }
            }
            _ => {
                let is_clause = node.kind() == "import_clause";
                let mut cur = node.walk();
                for sub in node.children(&mut cur) {
                    if is_clause && sub.kind() == "identifier" {
                        insert_trimmed(node_text(sub, src), out);
                    } else if is_clause
                        || matches!(
                            sub.kind(),
                            "import_clause"
                                | "named_imports"
                                | "import_specifier"
                                | "namespace_import"
                                | "import_require_clause"
                        )
                    {
                        stack.push(sub);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/languages/js_ts_scope_shadow.rs"]
mod tests;
