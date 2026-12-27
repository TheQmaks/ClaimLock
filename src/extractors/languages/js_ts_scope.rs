use std::collections::{BTreeMap, BTreeSet, HashSet};

use tree_sitter::Node;

use super::js_ts_cjs::{bind_cjs_require_pattern, merge_cjs_multi_binding};
use super::js_ts_rebindings::first_non_comment_named_child;
pub(super) use super::js_ts_scope_shadow::js_node_shadows_require_with_parent;
pub(crate) use super::js_ts_scope_shadow::js_root_shadows_require;
use super::js_ts_scope_shadow::js_scope_body_shadows_require;
use super::js_ts_using::{
    collect_ts_using_assignments, extract_cjs_require_target, extract_js_dynamic_import_rhs_target,
    has_js_lexical_for_kind, is_js_var_for_in,
};
use super::{ImportBudget, MAX_AST_DEPTH, node_text};

#[derive(Debug, Default)]
pub(crate) struct JsScopeBindings {
    pub(crate) map: BTreeMap<String, String>,
    pub(crate) multi_map: BTreeMap<String, Vec<String>>,
    pub(crate) all: BTreeSet<String>,
    pub(crate) shadowed: HashSet<String>,
    pub(crate) type_shadowed: HashSet<String>,
    pub(crate) depth_exceeded: bool,
    pub(crate) exhausted: bool,
}

impl JsScopeBindings {
    pub(crate) fn is_empty(&self) -> bool {
        self.map.is_empty()
            && self.multi_map.is_empty()
            && self.all.is_empty()
            && self.shadowed.is_empty()
            && self.type_shadowed.is_empty()
    }
}

pub(super) fn is_js_control_flow_container(kind: &str) -> bool {
    matches!(
        kind,
        "if_statement"
            | "else_clause"
            | "try_statement"
            | "catch_clause"
            | "finally_clause"
            | "for_statement"
            | "for_in_statement"
            | "while_statement"
            | "do_statement"
            | "switch_statement"
            | "switch_body"
            | "switch_case"
            | "switch_default"
            | "statement_block"
            | "labeled_statement"
            | "with_statement"
    )
}

pub(super) fn is_js_named_decl(kind: &str) -> bool {
    matches!(
        kind,
        "function_declaration"
            | "generator_function_declaration"
            | "function_signature"
            | "class_declaration"
            | "abstract_class_declaration"
            | "enum_declaration"
            | "internal_module"
            | "module"
            | "import_alias"
    )
}

fn is_js_dual_ns_decl(kind: &str) -> bool {
    matches!(
        kind,
        "class_declaration"
            | "abstract_class_declaration"
            | "enum_declaration"
            | "internal_module"
            | "module"
            | "import_alias"
    )
}

pub(super) fn unwrap_ts_expr_stmt_module(node: Node<'_>) -> Option<Node<'_>> {
    // tree-sitter-typescript wraps bare `namespace Foo { ... }` in `expression_statement`.
    (node.kind() == "expression_statement")
        .then(|| first_non_comment_named_child(node))
        .flatten()
        .filter(|inner| matches!(inner.kind(), "internal_module" | "module"))
}

pub(super) fn js_named_decl_root_node(decl: Node<'_>) -> Option<Node<'_>> {
    if decl.kind() == "import_alias" {
        return first_non_comment_named_child(decl).filter(|n| n.kind() == "identifier");
    }
    let mut name_node = decl.child_by_field_name("name")?;
    if matches!(decl.kind(), "internal_module" | "module") {
        for _ in 0..MAX_AST_DEPTH {
            if matches!(name_node.kind(), "nested_identifier" | "member_expression") {
                name_node = name_node.child_by_field_name("object")?;
            } else {
                break;
            }
        }
        return (name_node.kind() == "identifier").then_some(name_node);
    }
    Some(name_node)
}

pub(super) fn is_js_root_type_shadow_decl(kind: &str) -> bool {
    matches!(kind, "type_alias_declaration" | "interface_declaration") || is_js_dual_ns_decl(kind)
}

pub(super) fn insert_js_decl_name(node: Node<'_>, src: &[u8], out: &mut HashSet<String>) {
    if let Some(name_node) = js_named_decl_root_node(node) {
        insert_trimmed(node_text(name_node, src), out);
    }
}

pub(super) fn record_js_root_decl_shadows(
    decl: Node<'_>,
    include_class_expr: bool,
    src: &[u8],
    type_shadowed: &mut HashSet<String>,
    value_shadowed: &mut HashSet<String>,
) {
    if is_js_root_type_shadow_decl(decl.kind()) {
        insert_js_decl_name(decl, src, type_shadowed);
    }
    if matches!(
        decl.kind(),
        "lexical_declaration" | "variable_declaration" | "using_declaration"
    ) {
        collect_js_decl_names(decl, src, value_shadowed);
    } else if is_js_named_decl(decl.kind()) || (include_class_expr && decl.kind() == "class") {
        insert_js_decl_name(decl, src, value_shadowed);
    }
}

struct JsScopedWalkCtx<'a> {
    is_fn_body: bool,
    req_shadowed: bool,
    src: &'a [u8],
    out: &'a mut JsScopeBindings,
    multi_sets: &'a mut BTreeMap<String, BTreeSet<String>>,
    budget: &'a mut ImportBudget,
}

/// Extracts `CommonJS` `require(...)` bindings and non-import lexical shadows for a single JS/TS
/// scope (`statement_block`, `switch_body`, `for_statement`, `for_in_statement`, `catch_clause`,
/// or expression-body `arrow_function`), soundly retaining and accumulating hoisted `var` bindings.
#[cfg(test)]
pub(crate) fn extract_js_scope_bindings(
    scope_node: Node<'_>,
    is_fn_body: bool,
    outer_require_shadowed: bool,
    src: &[u8],
) -> JsScopeBindings {
    extract_js_scope_bindings_with_parent(scope_node, is_fn_body, outer_require_shadowed, None, src)
}

pub(crate) fn extract_js_scope_bindings_with_parent(
    scope_node: Node<'_>,
    is_fn_body: bool,
    outer_require_shadowed: bool,
    parent: Option<Node<'_>>,
    src: &[u8],
) -> JsScopeBindings {
    let mut out = JsScopeBindings::default();
    let mut budget = ImportBudget::default();
    collect_js_scope_header_shadows(scope_node, is_fn_body, parent, src, &mut out.shadowed);
    if scope_node.kind() == "catch_clause" {
        extract_js_catch_var_bindings(
            scope_node,
            outer_require_shadowed,
            src,
            &mut out,
            &mut budget,
        );
        out.exhausted = budget.is_exhausted();
        return out;
    }
    let req_shadowed = outer_require_shadowed
        || out.shadowed.contains("require")
        || js_scope_body_shadows_require(scope_node, is_fn_body, src);
    if matches!(scope_node.kind(), "for_in_statement" | "arrow_function") {
        return out;
    }
    let mut stack = Vec::new();
    push_js_scope_initial_nodes(scope_node, &mut stack);
    let mut multi_sets = BTreeMap::new();
    let mut ctx = JsScopedWalkCtx {
        is_fn_body,
        req_shadowed,
        src,
        out: &mut out,
        multi_sets: &mut multi_sets,
        budget: &mut budget,
    };
    while let Some((node, depth)) = stack.pop() {
        if ctx.budget.is_exhausted() {
            break;
        }
        if depth >= MAX_AST_DEPTH {
            ctx.out.depth_exceeded = true;
            break;
        }
        step_js_scope_node(node, depth, &mut ctx, &mut stack);
    }
    out.multi_map = multi_sets
        .into_iter()
        .map(|(k, set)| (k, set.into_iter().collect()))
        .collect();
    out.exhausted = budget.is_exhausted();
    out
}

fn extract_js_catch_var_bindings(
    catch_node: Node<'_>,
    outer_require_shadowed: bool,
    src: &[u8],
    out: &mut JsScopeBindings,
    budget: &mut ImportBudget,
) {
    let Some(param) = catch_node
        .child_by_field_name("parameter")
        .filter(|p| p.kind() == "identifier")
    else {
        return;
    };
    let catch_name = node_text(param, src).trim();
    let Some(body) = catch_node.child_by_field_name("body") else {
        return;
    };
    if catch_name.is_empty() {
        return;
    }
    let req_shadowed = outer_require_shadowed
        || out.shadowed.contains("require")
        || js_scope_body_shadows_require(body, false, src);
    let mut multi_sets: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut stack = Vec::new();
    push_js_scope_initial_nodes(body, &mut stack);
    while let Some((node, depth)) = stack.pop() {
        if budget.is_exhausted() {
            break;
        }
        if depth >= MAX_AST_DEPTH {
            out.depth_exceeded = true;
            break;
        }
        if node.kind() == "variable_declaration" {
            apply_js_catch_var_decl(
                node,
                catch_name,
                req_shadowed,
                src,
                out,
                &mut multi_sets,
                budget,
            );
        } else if node.kind() == "catch_clause" {
            let shadows_same = node.child_by_field_name("parameter").is_some_and(|p| {
                p.kind() == "identifier" && node_text(p, src).trim() == catch_name
            });
            if !shadows_same {
                let start = stack.len();
                let mut cur = node.walk();
                stack.extend(node.children(&mut cur).map(|c| (c, depth + 1)));
                stack[start..].reverse();
            }
        } else if is_js_control_flow_container(node.kind()) {
            let start = stack.len();
            let mut cur = node.walk();
            stack.extend(node.children(&mut cur).map(|c| (c, depth + 1)));
            stack[start..].reverse();
        }
    }
    out.multi_map = multi_sets
        .into_iter()
        .map(|(k, set)| (k, set.into_iter().collect()))
        .collect();
}

fn apply_js_catch_var_decl(
    decl: Node<'_>,
    catch_name: &str,
    req_shadowed: bool,
    src: &[u8],
    out: &mut JsScopeBindings,
    multi_sets: &mut BTreeMap<String, BTreeSet<String>>,
    budget: &mut ImportBudget,
) {
    let mut cur = decl.walk();
    for child in decl.children(&mut cur) {
        if budget.is_exhausted() {
            return;
        }
        if child.kind() != "variable_declarator" {
            continue;
        }
        let Some(name_node) = child.child_by_field_name("name") else {
            continue;
        };
        let target = child.child_by_field_name("value").and_then(|val| {
            (!req_shadowed)
                .then(|| extract_cjs_require_target(val, src))
                .flatten()
                .or_else(|| extract_js_dynamic_import_rhs_target(val, src))
        });
        let Some(base) = target else {
            continue;
        };
        let mut lhs_names = HashSet::new();
        collect_js_pattern_binding_names(name_node, src, &mut lhs_names);
        if !lhs_names.contains(catch_name) {
            continue;
        }
        let mut bound = BTreeMap::new();
        bind_cjs_require_pattern(name_node, &base, src, &mut bound, &mut out.all, budget);
        if budget.is_exhausted() {
            return;
        }
        if let Some(val) = bound.remove(catch_name) {
            out.shadowed.remove(catch_name);
            merge_cjs_multi_binding(&mut out.map, multi_sets, catch_name.to_owned(), val);
        }
    }
}

fn step_js_scope_node<'tree>(
    node: Node<'tree>,
    depth: usize,
    ctx: &mut JsScopedWalkCtx<'_>,
    stack: &mut Vec<(Node<'tree>, usize)>,
) {
    if (depth == 0 && matches!(node.kind(), "lexical_declaration" | "using_declaration"))
        || (ctx.is_fn_body && node.kind() == "variable_declaration")
    {
        apply_js_scoped_decl(node, ctx);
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
    } else if depth == 0 && is_js_named_decl(node.kind()) {
        apply_js_named_decl_shadow(node, ctx.src, ctx.out, ctx.multi_sets);
    } else if depth == 0
        && let Some(inner) = unwrap_ts_expr_stmt_module(node)
    {
        stack.push((inner, 0));
    } else if depth == 0
        && matches!(
            node.kind(),
            "type_alias_declaration" | "interface_declaration"
        )
    {
        if let Some(n) = node.child_by_field_name("name") {
            insert_trimmed(node_text(n, ctx.src), &mut ctx.out.type_shadowed);
        }
    } else if depth == 0 {
        let assigns = collect_ts_using_assignments(node);
        if !assigns.is_empty() {
            for assign in assigns {
                if let Some(left) = assign.child_by_field_name("left") {
                    apply_js_scoped_binding(left, assign.child_by_field_name("right"), false, ctx);
                }
            }
        } else if ctx.is_fn_body && is_js_control_flow_container(node.kind()) {
            push_js_scope_control_children(node, depth, ctx, stack);
        }
    } else if ctx.is_fn_body && is_js_control_flow_container(node.kind()) {
        push_js_scope_control_children(node, depth, ctx, stack);
    }
}

fn apply_js_named_decl_shadow(
    node: Node<'_>,
    src: &[u8],
    out: &mut JsScopeBindings,
    multi_sets: &mut BTreeMap<String, BTreeSet<String>>,
) {
    let Some(n) = js_named_decl_root_node(node) else {
        return;
    };
    let name = node_text(n, src).trim();
    let is_hoisted_fn = matches!(
        node.kind(),
        "function_declaration" | "generator_function_declaration" | "function_signature"
    );
    if !(name.is_empty() || is_hoisted_fn && out.map.contains_key(name)) {
        out.map.remove(name);
        multi_sets.remove(name);
        out.shadowed.insert(name.to_owned());
        if is_js_dual_ns_decl(node.kind()) {
            out.type_shadowed.insert(name.to_owned());
        }
    }
}

fn push_js_scope_control_children<'tree>(
    node: Node<'tree>,
    depth: usize,
    ctx: &mut JsScopedWalkCtx<'_>,
    stack: &mut Vec<(Node<'tree>, usize)>,
) {
    if is_js_var_for_in(node)
        && let Some(left) = node.child_by_field_name("left")
    {
        let mut names = HashSet::new();
        collect_js_pattern_binding_names(left, ctx.src, &mut names);
        for name in names {
            // `for (var x of/in ...)` leaves `x` unchanged when the iterable is empty.
            if !ctx.out.map.contains_key(&name) {
                ctx.out.shadowed.insert(name);
            }
        }
    }
    let start = stack.len();
    let mut cur = node.walk();
    stack.extend(node.children(&mut cur).map(|c| (c, depth + 1)));
    stack[start..].reverse();
}

pub(super) fn push_js_scope_initial_nodes<'tree>(
    scope_node: Node<'tree>,
    stack: &mut Vec<(Node<'tree>, usize)>,
) {
    let start = stack.len();
    let mut cur = scope_node.walk();
    if scope_node.kind() == "switch_body" {
        for case_node in scope_node.children(&mut cur) {
            if matches!(case_node.kind(), "switch_case" | "switch_default") {
                let mut case_cur = case_node.walk();
                stack.extend(case_node.children(&mut case_cur).map(|c| (c, 0usize)));
            }
        }
    } else {
        stack.extend(scope_node.children(&mut cur).map(|c| (c, 0usize)));
    }
    stack[start..].reverse();
}

fn collect_js_scope_header_shadows(
    scope_node: Node<'_>,
    is_fn_body: bool,
    parent: Option<Node<'_>>,
    src: &[u8],
    shadowed: &mut HashSet<String>,
) {
    match scope_node.kind() {
        "statement_block" if is_fn_body => {
            if let Some(parent) = parent.or_else(|| scope_node.parent()) {
                if matches!(parent.kind(), "function_expression" | "generator_function")
                    && let Some(n) = parent.child_by_field_name("name")
                {
                    insert_trimmed(node_text(n, src), shadowed);
                }
                collect_js_fn_param_names(parent, src, shadowed);
            }
        }
        "arrow_function" => collect_js_fn_param_names(scope_node, src, shadowed),
        "catch_clause" => {
            if let Some(param) = scope_node.child_by_field_name("parameter") {
                collect_js_pattern_binding_names(param, src, shadowed);
            }
        }
        "for_in_statement" if has_js_lexical_for_kind(scope_node) => {
            if let Some(left) = scope_node.child_by_field_name("left") {
                collect_js_pattern_binding_names(left, src, shadowed);
            }
        }
        _ => {}
    }
}

fn apply_js_scoped_decl(decl: Node<'_>, ctx: &mut JsScopedWalkCtx<'_>) {
    let is_var_decl = decl.kind() == "variable_declaration";
    let mut cur = decl.walk();
    for child in decl.children(&mut cur) {
        if ctx.budget.is_exhausted() {
            return;
        }
        if child.kind() != "variable_declarator" {
            continue;
        }
        if let Some(name_node) = child.child_by_field_name("name") {
            apply_js_scoped_binding(
                name_node,
                child.child_by_field_name("value"),
                is_var_decl,
                ctx,
            );
        }
    }
}

fn apply_js_scoped_binding(
    name_node: Node<'_>,
    val_node: Option<Node<'_>>,
    is_var_decl: bool,
    ctx: &mut JsScopedWalkCtx<'_>,
) {
    let mut lhs_names = HashSet::new();
    collect_js_pattern_binding_names(name_node, ctx.src, &mut lhs_names);
    let target = val_node.and_then(|val| {
        (!ctx.req_shadowed)
            .then(|| extract_cjs_require_target(val, ctx.src))
            .flatten()
            .or_else(|| extract_js_dynamic_import_rhs_target(val, ctx.src))
    });
    if let Some(base) = target {
        let mut bound = BTreeMap::new();
        bind_cjs_require_pattern(
            name_node,
            &base,
            ctx.src,
            &mut bound,
            &mut ctx.out.all,
            ctx.budget,
        );
        if ctx.budget.is_exhausted() {
            return;
        }
        for (k, v) in &bound {
            ctx.out.shadowed.remove(k);
            // Flow-insensitive function-wide `var` frame must retain all prior require targets.
            if is_var_decl {
                merge_cjs_multi_binding(&mut ctx.out.map, ctx.multi_sets, k.clone(), v.clone());
            } else {
                ctx.multi_sets.remove(k);
                ctx.out.map.insert(k.clone(), v.clone());
            }
        }
        for lhs in lhs_names {
            if !(bound.contains_key(&lhs) || (is_var_decl && ctx.out.map.contains_key(&lhs))) {
                ctx.out.map.remove(&lhs);
                ctx.multi_sets.remove(&lhs);
                ctx.out.shadowed.insert(lhs);
            }
        }
    } else {
        for lhs in lhs_names {
            if is_var_decl && ctx.out.map.contains_key(&lhs) {
                continue;
            }
            ctx.out.map.remove(&lhs);
            ctx.multi_sets.remove(&lhs);
            ctx.out.shadowed.insert(lhs);
        }
    }
}

pub(super) fn collect_js_decl_names(decl: Node<'_>, src: &[u8], out: &mut HashSet<String>) {
    let mut cur = decl.walk();
    for child in decl.children(&mut cur) {
        if child.kind() == "variable_declarator"
            && let Some(name) = child.child_by_field_name("name")
        {
            collect_js_pattern_binding_names(name, src, out);
        }
    }
}

pub(crate) fn collect_js_single_param_names(
    param: Node<'_>,
    src: &[u8],
    out: &mut HashSet<String>,
) {
    match param.kind() {
        "required_parameter" | "optional_parameter" => {
            if let Some(pat) = param.child_by_field_name("pattern") {
                collect_js_pattern_binding_names(pat, src, out);
            }
        }
        _ => collect_js_pattern_binding_names(param, src, out),
    }
}

pub(crate) fn collect_js_type_param_names(owner: Node<'_>, src: &[u8]) -> Option<HashSet<String>> {
    let mut cur = owner.walk();
    let tp_list = owner
        .children(&mut cur)
        .find(|c| c.kind() == "type_parameters")?;
    let mut out = HashSet::new();
    let mut tcur = tp_list.walk();
    for tp in tp_list.named_children(&mut tcur) {
        if tp.kind() != "type_parameter" {
            continue;
        }
        if let Some(name) = tp.child_by_field_name("name") {
            insert_trimmed(node_text(name, src), &mut out);
        } else {
            let mut pcur = tp.walk();
            if let Some(id) = tp
                .named_children(&mut pcur)
                .find(|c| matches!(c.kind(), "type_identifier" | "identifier"))
            {
                insert_trimmed(node_text(id, src), &mut out);
            }
        }
    }
    (!out.is_empty()).then_some(out)
}

pub(crate) fn collect_js_fn_param_names(fn_node: Node<'_>, src: &[u8], out: &mut HashSet<String>) {
    if let Some(param) = fn_node.child_by_field_name("parameter") {
        collect_js_pattern_binding_names(param, src, out);
    }
    if let Some(params) = fn_node.child_by_field_name("parameters") {
        let mut cur = params.walk();
        for p in params.named_children(&mut cur) {
            collect_js_single_param_names(p, src, out);
        }
    }
}

pub(crate) fn collect_js_pattern_binding_names(
    root: Node<'_>,
    src: &[u8],
    out: &mut HashSet<String>,
) {
    let mut stack = vec![(root, 0usize)];
    while let Some((node, d)) = stack.pop() {
        if d >= MAX_AST_DEPTH {
            continue;
        }
        match node.kind() {
            "identifier" | "shorthand_property_identifier_pattern" => {
                insert_trimmed(node_text(node, src), out);
            }
            "assignment_pattern" | "object_assignment_pattern" => {
                if let Some(left) = node.child_by_field_name("left") {
                    stack.push((left, d + 1));
                }
            }
            "pair_pattern" => {
                if let Some(val) = node.child_by_field_name("value") {
                    stack.push((val, d + 1));
                }
            }
            "rest_pattern" => {
                if let Some(inner) = first_non_comment_named_child(node) {
                    stack.push((inner, d + 1));
                }
            }
            "object_pattern" | "array_pattern" => {
                let mut cur = node.walk();
                for item in node.named_children(&mut cur) {
                    stack.push((item, d + 1));
                }
            }
            _ => {}
        }
    }
}

pub(super) fn insert_trimmed(raw: &str, out: &mut HashSet<String>) {
    let t = raw.trim();
    if !t.is_empty() {
        out.insert(t.to_owned());
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/languages/js_ts_scope.rs"]
mod tests;
