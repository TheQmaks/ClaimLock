use std::collections::HashSet;

use tree_sitter::Node;

use super::js_ts_rebindings::{
    collect_js_decl_names_slices, collect_js_pattern_binding_slices,
    collect_js_stmt_lexical_shadows, first_non_comment_named_child,
};
use super::js_ts_using::{collect_ts_using_assignments, is_js_var_for_in};
use super::{MAX_AST_DEPTH, node_text};

#[derive(Default)]
pub(super) struct JsModuleRebindCtx<'a> {
    pub(super) is_strict: bool,
    pub(super) top_lexical: HashSet<&'a str>,
}

impl<'a> JsModuleRebindCtx<'a> {
    pub(super) fn from_program(program: Node<'_>, src: &'a [u8]) -> Self {
        let mut is_strict = false;
        let mut top_lexical = HashSet::new();
        let mut in_prologue = true;
        let mut cur = program.walk();
        for child in program.children(&mut cur) {
            if !child.is_named() || child.kind() == "comment" {
                continue;
            }
            if in_prologue {
                if child.kind() == "expression_statement"
                    && let Some(first) = first_non_comment_named_child(child)
                    && first.kind() == "string"
                {
                    let raw = node_text(first, src).trim();
                    if raw == "\"use strict\"" || raw == "'use strict'" {
                        is_strict = true;
                    }
                    continue;
                }
                in_prologue = false;
            }
            match child.kind() {
                "import_statement" | "export_statement" => is_strict = true,
                "lexical_declaration" | "using_declaration" => {
                    collect_js_decl_names_slices(child, src, &mut top_lexical);
                }
                "class_declaration" | "abstract_class_declaration" | "enum_declaration" => {
                    if let Some(name) = child.child_by_field_name("name") {
                        let t = node_text(name, src).trim();
                        if !t.is_empty() {
                            top_lexical.insert(t);
                        }
                    }
                }
                "expression_statement" => {
                    for assign in collect_ts_using_assignments(child) {
                        if let Some(left) = assign.child_by_field_name("left") {
                            collect_js_pattern_binding_slices(left, src, &mut top_lexical);
                        }
                    }
                }
                _ => {}
            }
        }
        Self {
            is_strict,
            top_lexical,
        }
    }

    #[cfg(test)]
    pub(super) fn from_node(mut node: Node<'_>, src: &'a [u8]) -> Self {
        for _ in 0..MAX_AST_DEPTH {
            if node.kind() == "program" {
                return Self::from_program(node, src);
            }
            let Some(parent) = node.parent() else {
                break;
            };
            node = parent;
        }
        Self::default()
    }
}

fn step_ancestor<'tree>(
    cur: Node<'tree>,
    ancestors: Option<&[Node<'tree>]>,
    idx: &mut usize,
) -> Option<Node<'tree>> {
    if let Some(chain) = ancestors {
        if *idx == 0 {
            return None;
        }
        *idx -= 1;
        Some(chain[*idx])
    } else {
        cur.parent()
    }
}

pub(crate) fn is_ts_type_query_root_with_ancestors<'a>(
    mut node: Node<'a>,
    ancestors: Option<&[Node<'a>]>,
) -> bool {
    if node.kind() != "identifier" {
        return false;
    }
    let mut idx = ancestors.map_or(0, <[Node<'_>]>::len);
    for _ in 0..MAX_AST_DEPTH {
        let Some(parent) = step_ancestor(node, ancestors, &mut idx) else {
            return false;
        };
        let id = node.id();
        match parent.kind() {
            "type_query" => return true,
            "member_expression" | "nested_identifier" | "subscript_expression" => {
                if parent
                    .child_by_field_name("object")
                    .is_none_or(|o| o.id() != id)
                {
                    return false;
                }
                node = parent;
            }
            "instantiation_expression" => {
                if parent
                    .child_by_field_name("function")
                    .is_none_or(|f| f.id() != id)
                {
                    return false;
                }
                node = parent;
            }
            _ => return false,
        }
    }
    false
}

pub(crate) fn is_ts_nested_type_root_with_ancestors<'a>(
    mut node: Node<'a>,
    ancestors: Option<&[Node<'a>]>,
) -> bool {
    if node.kind() != "identifier" {
        return false;
    }
    let mut idx = ancestors.map_or(0, <[Node<'_>]>::len);
    for _ in 0..MAX_AST_DEPTH {
        let Some(parent) = step_ancestor(node, ancestors, &mut idx) else {
            return false;
        };
        let id = node.id();
        match parent.kind() {
            "nested_type_identifier" => {
                return parent
                    .child_by_field_name("module")
                    .is_some_and(|m| m.id() == id);
            }
            "nested_identifier" => {
                if parent
                    .child_by_field_name("object")
                    .is_none_or(|o| o.id() != id)
                {
                    return false;
                }
                node = parent;
            }
            _ => return false,
        }
    }
    false
}

pub(crate) fn is_ts_type_export_specifier_ref_with_ancestors(
    node: Node<'_>,
    ancestors: Option<&[Node<'_>]>,
) -> bool {
    if node.kind() != "identifier" {
        return false;
    }
    let parent = match ancestors {
        Some(chain) => chain.last().copied(),
        None => node.parent(),
    };
    let Some(parent) = parent else {
        return false;
    };
    if parent.kind() != "export_specifier"
        || parent
            .child_by_field_name("name")
            .is_none_or(|n| n.id() != node.id())
    {
        return false;
    }
    has_js_type_modifier(parent)
        || match ancestors {
            Some(chain) => chain.len().checked_sub(3).map(|i| chain[i]),
            None => parent.parent().and_then(|p| p.parent()),
        }
        .is_some_and(|stmt| stmt.kind() == "export_statement" && has_js_type_modifier(stmt))
}

pub(crate) fn has_js_type_modifier(node: Node<'_>) -> bool {
    let mut cur = node.walk();
    node.children(&mut cur)
        .any(|c| !c.is_named() && matches!(c.kind(), "type" | "typeof"))
}

pub(crate) fn is_ts_type_only_export_specifier(spec: Node<'_>) -> bool {
    if spec.kind() != "export_specifier" {
        return false;
    }
    has_js_type_modifier(spec)
        || spec
            .parent()
            .and_then(|p| p.parent())
            .is_some_and(|stmt| stmt.kind() == "export_statement" && has_js_type_modifier(stmt))
}

fn is_decorator_param_kind(kind: &str) -> bool {
    matches!(
        kind,
        "required_parameter" | "optional_parameter" | "rest_parameter"
    )
}

pub(crate) fn collect_js_param_decorators(params: Node<'_>) -> Vec<Node<'_>> {
    let mut out = Vec::new();
    let mut cur = params.walk();
    for p in params.children(&mut cur) {
        if p.kind() == "decorator" {
            out.push(p);
        } else if is_decorator_param_kind(p.kind()) {
            let mut pcur = p.walk();
            for sub in p.children(&mut pcur) {
                if sub.kind() == "decorator" {
                    out.push(sub);
                }
            }
        }
    }
    out
}

fn has_param_decorator(formal_params: Node<'_>) -> bool {
    let mut cur = formal_params.walk();
    for p in formal_params.children(&mut cur) {
        if p.kind() == "decorator" {
            return true;
        }
        if is_decorator_param_kind(p.kind()) {
            let mut pcur = p.walk();
            if p.children(&mut pcur).any(|sub| sub.kind() == "decorator") {
                return true;
            }
        }
    }
    false
}

fn partition_formal_params<'tree>(
    formal_params: Node<'tree>,
    outer: &mut Vec<JsFnHeaderItem<'tree>>,
    inner: &mut Vec<JsFnHeaderItem<'tree>>,
) {
    let mut cur = formal_params.walk();
    for p in formal_params.children(&mut cur) {
        if p.kind() == "decorator" {
            outer.push(JsFnHeaderItem {
                node: p,
                depth_off: 2,
                parents: [Some(formal_params), None],
            });
        } else if is_decorator_param_kind(p.kind()) {
            let mut pcur = p.walk();
            for sub in p.children(&mut pcur) {
                let item = JsFnHeaderItem {
                    node: sub,
                    depth_off: 3,
                    parents: [Some(formal_params), Some(p)],
                };
                if sub.kind() == "decorator" {
                    outer.push(item);
                } else {
                    inner.push(item);
                }
            }
        } else {
            inner.push(JsFnHeaderItem {
                node: p,
                depth_off: 2,
                parents: [Some(formal_params), None],
            });
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct JsFnHeaderItem<'tree> {
    pub(crate) node: Node<'tree>,
    pub(crate) depth_off: usize,
    pub(crate) parents: [Option<Node<'tree>>; 2],
}

pub(crate) struct JsFnHeaderParts<'tree> {
    pub(crate) outer: Vec<JsFnHeaderItem<'tree>>,
    pub(crate) inner: Vec<JsFnHeaderItem<'tree>>,
}

#[cfg(test)]
pub(crate) struct JsFnHeaderChildren<'tree> {
    pub(crate) outer: Vec<(Node<'tree>, usize)>,
    pub(crate) inner: Vec<(Node<'tree>, usize)>,
}

/// Splits a JS/TS function or method header node into `(outer, inner)` children paired with
/// their relative depth offsets and skipped ancestor nodes so decorators, computed property
/// names, and parameter decorators evaluate outside the parameter scope without `Node::parent()`.
pub(crate) fn collect_js_fn_header_parts(node: Node<'_>) -> JsFnHeaderParts<'_> {
    let computed_name_id = node
        .child_by_field_name("name")
        .filter(|n| n.kind() == "computed_property_name")
        .map(|n| n.id());
    let mut outer = Vec::new();
    let mut inner = Vec::new();
    let mut cur = node.walk();
    for child in node.children(&mut cur) {
        if child.kind() == "decorator" || Some(child.id()) == computed_name_id {
            outer.push(JsFnHeaderItem {
                node: child,
                depth_off: 1,
                parents: [None, None],
            });
        } else if child.kind() == "formal_parameters" && has_param_decorator(child) {
            partition_formal_params(child, &mut outer, &mut inner);
        } else {
            inner.push(JsFnHeaderItem {
                node: child,
                depth_off: 1,
                parents: [None, None],
            });
        }
    }
    JsFnHeaderParts { outer, inner }
}

#[cfg(test)]
pub(crate) fn collect_js_fn_header_children(node: Node<'_>) -> JsFnHeaderChildren<'_> {
    let parts = collect_js_fn_header_parts(node);
    JsFnHeaderChildren {
        outer: parts
            .outer
            .into_iter()
            .map(|i| (i.node, i.depth_off))
            .collect(),
        inner: parts
            .inner
            .into_iter()
            .map(|i| (i.node, i.depth_off))
            .collect(),
    }
}

/// Disambiguates tree-sitter's `{ L: function f() {} }` statement-position parse
/// (`expression_statement -> object -> pair(property_identifier, function_expression)`),
/// returning `(ident, fn_node)` when it represents a sloppy-mode labeled function declaration.
pub(super) fn ambiguous_block_labeled_fn<'a, 'tree>(
    expr_stmt: Node<'tree>,
    src: &'a [u8],
) -> Option<(&'a str, Node<'tree>)> {
    let mut cur = expr_stmt.walk();
    let mut top = expr_stmt
        .named_children(&mut cur)
        .filter(|c| c.kind() != "comment");
    let obj = top.next().filter(|n| n.kind() == "object")?;
    if top.next().is_some() {
        return None;
    }
    let mut ocur = obj.walk();
    let mut elems = obj
        .named_children(&mut ocur)
        .filter(|c| c.kind() != "comment");
    let pair = elems.next().filter(|n| n.kind() == "pair")?;
    if elems.next().is_some() {
        return None;
    }
    let key = pair.child_by_field_name("key")?;
    let val = pair.child_by_field_name("value")?;
    if key.kind() != "property_identifier" || val.kind() != "function_expression" {
        return None;
    }
    let mut vcur = val.walk();
    if val.children(&mut vcur).any(|c| c.kind() == "async") {
        return None;
    }
    let name_node = val.child_by_field_name("name")?;
    let ident = node_text(name_node, src).trim();
    (!ident.is_empty()).then_some((ident, val))
}

pub(super) fn is_annex_b_hoistable_fn(node: Node<'_>) -> bool {
    if node.kind() != "function_declaration" {
        return false;
    }
    let mut cur = node.walk();
    !node.children(&mut cur).any(|c| c.kind() == "async")
}

pub(super) fn is_js_rebinding_barrier(kind: &str) -> bool {
    matches!(
        kind,
        "import_statement"
            | "import_alias"
            | "ambient_declaration"
            | "module"
            | "internal_module"
            | "arrow_function"
            | "function_expression"
            | "generator_function"
            | "method_definition"
            | "interface_declaration"
            | "type_alias_declaration"
    )
}

pub(super) fn is_js_block_container(kind: &str) -> bool {
    matches!(
        kind,
        "statement_block"
            | "if_statement"
            | "else_clause"
            | "try_statement"
            | "catch_clause"
            | "finally_clause"
            | "for_statement"
            | "for_in_statement"
            | "while_statement"
            | "do_statement"
            | "switch_statement"
            | "switch_case"
            | "switch_default"
            | "labeled_statement"
    )
}

pub(super) fn collect_js_static_block_shadows<'a>(
    body: Node<'_>,
    src: &'a [u8],
    out: &mut HashSet<&'a str>,
) {
    let mut stack = vec![(body, 0usize)];
    while let Some((node, d)) = stack.pop() {
        if d >= MAX_AST_DEPTH {
            continue;
        }
        if d == 1 {
            collect_js_stmt_lexical_shadows(node, src, true, out);
        }
        match node.kind() {
            "variable_declaration" => collect_js_decl_names_slices(node, src, out),
            "for_in_statement" if is_js_var_for_in(node) => {
                if let Some(left) = node.child_by_field_name("left") {
                    collect_js_pattern_binding_slices(left, src, out);
                }
            }
            _ => {}
        }
        if node.id() == body.id()
            || is_js_block_container(node.kind())
            || matches!(node.kind(), "switch_body" | "else_clause" | "try_statement")
        {
            let mut cur = node.walk();
            for child in node.named_children(&mut cur) {
                if !is_js_rebinding_barrier(child.kind()) && child.kind() != "class_static_block" {
                    stack.push((child, d + 1));
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/languages/js_ts_decorators.rs"]
mod tests;
