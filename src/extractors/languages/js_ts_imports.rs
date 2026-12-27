use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use tree_sitter::Node;

use super::js_ts_cjs::{
    clear_js_root_decl_bindings, extract_cjs_require_decl, extract_ts_using_stmt_bindings,
};
use super::js_ts_decorators::{JsFnHeaderItem, collect_js_fn_header_parts};
use super::js_ts_esm_imports::{EsmImportSink, extract_reexport_stmt};
use super::js_ts_rebindings::first_non_comment_named_child;
use super::js_ts_scope::{
    collect_js_decl_names, collect_js_pattern_binding_names, insert_js_decl_name,
    is_js_control_flow_container, is_js_root_type_shadow_decl, js_node_shadows_require_with_parent,
    js_root_shadows_require, record_js_root_decl_shadows,
};
use super::js_ts_strings::decode_js_string_literal;
use super::js_ts_using::{
    classify_js_decl_rhs_dynamic_import_with_ancestors,
    classify_js_decl_rhs_require_with_ancestors, collect_ts_using_assignments,
    extract_js_static_dynamic_import_arg, extract_js_static_require_arg,
    extract_ts_import_dep_target_with_ancestors, is_js_var_for_in,
};
use super::{ImportBudget, JsTsExtractedImports, MAX_AST_DEPTH, node_text};

#[derive(Clone, Copy, PartialEq, Eq)]
enum JsImportWalkMode {
    Root,
    RootBlock,
    AmbientModule,
    NestedFn,
    TypeSubtree,
}

enum JsImportEvent<'tree> {
    Visit(Node<'tree>, usize, JsImportWalkMode, bool),
    PushAncestor(Node<'tree>),
    PopAncestor,
}

fn push_header_item<'tree>(
    stack: &mut Vec<JsImportEvent<'tree>>,
    item: JsFnHeaderItem<'tree>,
    depth: usize,
    mode: JsImportWalkMode,
    req_shadowed: bool,
) {
    if item.node.child_count() == 0 || is_js_non_exec_subtree(item.node.kind()) {
        return;
    }
    let mut pushed = 0usize;
    for p in item.parents.into_iter().flatten() {
        stack.push(JsImportEvent::PushAncestor(p));
        pushed += 1;
    }
    stack.push(JsImportEvent::Visit(
        item.node,
        depth + item.depth_off,
        mode,
        req_shadowed,
    ));
    for _ in 0..pushed {
        stack.push(JsImportEvent::PopAncestor);
    }
}

fn push_method_def_children<'tree>(
    stack: &mut Vec<JsImportEvent<'tree>>,
    node: Node<'tree>,
    depth: usize,
    outer_req_shadowed: bool,
    inner_req_shadowed: bool,
) {
    let parts = collect_js_fn_header_parts(node);
    let start = stack.len();
    for item in parts.outer {
        push_header_item(
            stack,
            item,
            depth,
            JsImportWalkMode::NestedFn,
            outer_req_shadowed,
        );
    }
    for item in parts.inner {
        push_header_item(
            stack,
            item,
            depth,
            JsImportWalkMode::NestedFn,
            inner_req_shadowed,
        );
    }
    stack[start..].reverse();
}

fn push_class_children<'tree>(
    stack: &mut Vec<JsImportEvent<'tree>>,
    node: Node<'tree>,
    next_depth: usize,
    outer_req_shadowed: bool,
    inner_req_shadowed: bool,
) {
    let start = stack.len();
    let mut cur = node.walk();
    for child in node.children(&mut cur) {
        if child.child_count() == 0 || is_js_non_exec_subtree(child.kind()) {
            continue;
        }
        let child_shadowed = if child.kind() == "decorator" {
            outer_req_shadowed
        } else {
            inner_req_shadowed
        };
        stack.push(JsImportEvent::Visit(
            child,
            next_depth,
            JsImportWalkMode::NestedFn,
            child_shadowed,
        ));
    }
    stack[start..].reverse();
}

fn push_children_in_order<'tree>(
    stack: &mut Vec<JsImportEvent<'tree>>,
    node: Node<'tree>,
    next_depth: usize,
    mode: JsImportWalkMode,
    req_shadowed: bool,
) {
    let start = stack.len();
    let mut cur = node.walk();
    for child in node.children(&mut cur) {
        if child.child_count() > 0 && !is_js_non_exec_subtree(child.kind()) {
            stack.push(JsImportEvent::Visit(child, next_depth, mode, req_shadowed));
        }
    }
    stack[start..].reverse();
}

fn is_js_non_exec_subtree(kind: &str) -> bool {
    matches!(kind, "comment" | "string" | "number" | "regex")
}

fn is_js_type_subtree_kind(kind: &str) -> bool {
    matches!(
        kind,
        "type_annotation" | "interface_declaration" | "type_alias_declaration"
    )
}

fn push_js_export_children<'tree>(
    stack: &mut Vec<JsImportEvent<'tree>>,
    node: Node<'tree>,
    next_depth: usize,
    ambient: bool,
    req_shadowed: bool,
    ctx: &mut JsImportWalkCtx<'_>,
) {
    let decl_id = node
        .child_by_field_name("declaration")
        .or_else(|| node.child_by_field_name("value"))
        .map(|d| d.id());
    let start = stack.len();
    let mut cur = node.walk();
    for child in node.children(&mut cur) {
        if child.child_count() == 0 || is_js_non_exec_subtree(child.kind()) {
            continue;
        }
        let is_decl = Some(child.id()) == decl_id;
        if !ambient && is_decl {
            record_js_root_decl_shadows(
                child,
                true,
                ctx.src,
                ctx.type_shadowed,
                ctx.value_shadowed,
            );
        }
        let next_mode = if is_js_type_subtree_kind(child.kind()) {
            JsImportWalkMode::TypeSubtree
        } else if ambient {
            JsImportWalkMode::AmbientModule
        } else if is_decl
            && matches!(
                child.kind(),
                "lexical_declaration" | "variable_declaration" | "ambient_declaration"
            )
        {
            JsImportWalkMode::Root
        } else {
            JsImportWalkMode::NestedFn
        };
        stack.push(JsImportEvent::Visit(
            child,
            next_depth,
            next_mode,
            req_shadowed,
        ));
    }
    stack[start..].reverse();
}

struct JsImportWalkCtx<'a> {
    src: &'a [u8],
    map: &'a mut BTreeMap<String, String>,
    multi_map: &'a mut BTreeMap<String, BTreeSet<String>>,
    type_map: &'a mut BTreeMap<String, String>,
    type_shadowed: &'a mut HashSet<String>,
    value_shadowed: &'a mut HashSet<String>,
    local_discard: BTreeMap<String, String>,
    all: &'a mut BTreeSet<String>,
    budget: &'a mut ImportBudget,
    using_seq_cache: HashMap<usize, bool>,
}

fn step_js_esm_directive<'tree>(
    node: Node<'tree>,
    next: usize,
    ambient: bool,
    req_shadowed: bool,
    ctx: &mut JsImportWalkCtx<'_>,
    stack: &mut Vec<JsImportEvent<'tree>>,
) {
    if node.kind() == "import_statement" {
        let mut sink = if ambient {
            EsmImportSink {
                map: &mut ctx.local_discard,
                type_map: None,
                all: ctx.all,
                budget: ctx.budget,
            }
        } else {
            EsmImportSink {
                map: ctx.map,
                type_map: Some(ctx.type_map),
                all: ctx.all,
                budget: ctx.budget,
            }
        };
        sink.process_import_statement(node, ctx.src);
    } else if let Some(source_node) = node.child_by_field_name("source") {
        let module = decode_js_string_literal(node_text(source_node, ctx.src));
        let reexport_map = if ambient {
            &mut ctx.local_discard
        } else {
            &mut *ctx.map
        };
        extract_reexport_stmt(node, &module, ctx.src, reexport_map, ctx.all, ctx.budget);
    } else {
        push_js_export_children(stack, node, next, ambient, req_shadowed, ctx);
    }
}

fn step_js_import_node<'tree>(
    entry: (Node<'tree>, usize, JsImportWalkMode, bool),
    ancestors: &[Node<'tree>],
    ctx: &mut JsImportWalkCtx<'_>,
    stack: &mut Vec<JsImportEvent<'tree>>,
) {
    let (node, depth, mode, req_shadowed) = entry;
    let next = depth + 1;
    match node.kind() {
        "program" => push_children_in_order(stack, node, next, mode, req_shadowed),
        "import_statement" | "export_statement"
            if matches!(
                mode,
                JsImportWalkMode::Root | JsImportWalkMode::AmbientModule
            ) =>
        {
            step_js_esm_directive(
                node,
                next,
                mode == JsImportWalkMode::AmbientModule,
                req_shadowed,
                ctx,
                stack,
            );
        }
        "ambient_declaration"
            if matches!(
                mode,
                JsImportWalkMode::Root | JsImportWalkMode::AmbientModule
            ) =>
        {
            step_js_ambient_decl(node, next, mode, req_shadowed, ctx, stack);
        }
        "type_annotation" | "interface_declaration" | "type_alias_declaration" => {
            if mode == JsImportWalkMode::Root && is_js_root_type_shadow_decl(node.kind()) {
                insert_js_decl_name(node, ctx.src, ctx.type_shadowed);
            }
            push_children_in_order(
                stack,
                node,
                next,
                JsImportWalkMode::TypeSubtree,
                req_shadowed,
            );
        }
        "enum_declaration" | "internal_module" | "module" | "import_alias" => {
            if mode == JsImportWalkMode::Root {
                record_js_root_decl_shadows(
                    node,
                    false,
                    ctx.src,
                    ctx.type_shadowed,
                    ctx.value_shadowed,
                );
            }
            let next_mode = if mode == JsImportWalkMode::AmbientModule
                && node.kind() == "module"
                && node
                    .child_by_field_name("name")
                    .is_some_and(|n| n.kind() == "string")
            {
                JsImportWalkMode::AmbientModule
            } else {
                JsImportWalkMode::NestedFn
            };
            push_children_in_order(stack, node, next, next_mode, req_shadowed);
        }
        _ => step_js_exec_import_node(node, next, mode, req_shadowed, ancestors, ctx, stack),
    }
}

fn step_js_ambient_decl<'tree>(
    node: Node<'tree>,
    next: usize,
    mode: JsImportWalkMode,
    req_shadowed: bool,
    ctx: &mut JsImportWalkCtx<'_>,
    stack: &mut Vec<JsImportEvent<'tree>>,
) {
    let inner = node
        .child_by_field_name("declaration")
        .or_else(|| first_non_comment_named_child(node));
    if mode == JsImportWalkMode::Root
        && let Some(decl) = inner
    {
        record_js_root_decl_shadows(decl, false, ctx.src, ctx.type_shadowed, ctx.value_shadowed);
    }
    let next_mode = if inner
        .is_some_and(|d| matches!(d.kind(), "type_alias_declaration" | "interface_declaration"))
    {
        JsImportWalkMode::TypeSubtree
    } else if inner.is_some_and(|d| {
        d.kind() == "module"
            && d.child_by_field_name("name")
                .is_some_and(|n| n.kind() == "string")
    }) || mode == JsImportWalkMode::AmbientModule
    {
        JsImportWalkMode::AmbientModule
    } else {
        JsImportWalkMode::NestedFn
    };
    push_children_in_order(stack, node, next, next_mode, req_shadowed);
}

fn step_js_exec_import_node<'tree>(
    node: Node<'tree>,
    next: usize,
    mode: JsImportWalkMode,
    req_shadowed: bool,
    ancestors: &[Node<'tree>],
    ctx: &mut JsImportWalkCtx<'_>,
    stack: &mut Vec<JsImportEvent<'tree>>,
) {
    match node.kind() {
        "function_declaration" | "generator_function_declaration" | "function_signature" => {
            if mode == JsImportWalkMode::Root {
                insert_js_decl_name(node, ctx.src, ctx.value_shadowed);
            }
            push_children_in_order(stack, node, next, JsImportWalkMode::NestedFn, req_shadowed);
        }
        "variable_declaration" | "lexical_declaration" | "using_declaration" => {
            step_js_decl_import_node(node, mode, req_shadowed, ctx);
            push_children_in_order(stack, node, next, JsImportWalkMode::NestedFn, req_shadowed);
        }
        "expression_statement" => {
            step_js_expr_stmt_import_node(node, mode, req_shadowed, ctx);
            push_children_in_order(stack, node, next, JsImportWalkMode::NestedFn, req_shadowed);
        }
        "call_expression" => {
            if extract_js_static_dynamic_import_arg(node, ctx.src).is_some() {
                if classify_js_decl_rhs_dynamic_import_with_ancestors(
                    node,
                    Some(ancestors),
                    ctx.src,
                    Some(&mut ctx.using_seq_cache),
                )
                .is_none()
                    && let Some(target) =
                        extract_ts_import_dep_target_with_ancestors(node, Some(ancestors), ctx.src)
                {
                    let _ =
                        ctx.budget
                            .try_insert_str(&mut ctx.local_discard, ctx.all, None, &target);
                }
            } else if !req_shadowed
                && let Some(module) = extract_js_static_require_arg(node, ctx.src)
                && classify_js_decl_rhs_require_with_ancestors(
                    node,
                    Some(ancestors),
                    ctx.src,
                    Some(&mut ctx.using_seq_cache),
                )
                .is_none()
            {
                let _ = ctx
                    .budget
                    .try_insert_str(&mut ctx.local_discard, ctx.all, None, &module);
            }
            push_children_in_order(stack, node, next, JsImportWalkMode::NestedFn, req_shadowed);
        }
        kind if is_js_control_flow_container(kind) => {
            step_js_control_flow(node, next, mode, req_shadowed, ctx, stack);
        }
        _ => push_children_in_order(stack, node, next, JsImportWalkMode::NestedFn, req_shadowed),
    }
}

fn step_js_expr_stmt_import_node(
    node: Node<'_>,
    mode: JsImportWalkMode,
    req_shadowed: bool,
    ctx: &mut JsImportWalkCtx<'_>,
) {
    let use_root = mode == JsImportWalkMode::Root;
    if use_root {
        // tree-sitter-typescript wraps bare `namespace Foo { ... }` in `expression_statement`.
        if let Some(inner) = first_non_comment_named_child(node)
            && matches!(inner.kind(), "internal_module" | "module")
        {
            record_js_root_decl_shadows(
                inner,
                false,
                ctx.src,
                ctx.type_shadowed,
                ctx.value_shadowed,
            );
        }
        for assign in collect_ts_using_assignments(node) {
            if let Some(left) = assign.child_by_field_name("left") {
                collect_js_pattern_binding_names(left, ctx.src, ctx.value_shadowed);
            }
        }
    }
    extract_ts_using_stmt_bindings(
        node,
        use_root,
        req_shadowed,
        ctx.src,
        ctx.map,
        ctx.all,
        ctx.budget,
    );
}

fn step_js_decl_import_node(
    node: Node<'_>,
    mode: JsImportWalkMode,
    req_shadowed: bool,
    ctx: &mut JsImportWalkCtx<'_>,
) {
    let is_root = mode == JsImportWalkMode::Root;
    let is_var_decl = node.kind() == "variable_declaration";
    let use_root = is_root || (is_var_decl && mode == JsImportWalkMode::RootBlock);
    if use_root {
        collect_js_decl_names(node, ctx.src, ctx.value_shadowed);
        let clear_overwrites = is_root && !is_var_decl;
        if req_shadowed && clear_overwrites {
            clear_js_root_decl_bindings(node, ctx.src, ctx.map, ctx.multi_map);
        }
        extract_cjs_require_decl(
            node,
            ctx.src,
            &mut super::js_ts_cjs::CjsDeclSink {
                map: ctx.map,
                multi_map: Some(&mut *ctx.multi_map),
                all: ctx.all,
                budget: ctx.budget,
            },
            !req_shadowed && clear_overwrites,
            req_shadowed,
        );
    } else {
        extract_cjs_require_decl(
            node,
            ctx.src,
            &mut super::js_ts_cjs::CjsDeclSink {
                map: &mut ctx.local_discard,
                multi_map: None,
                all: ctx.all,
                budget: ctx.budget,
            },
            false,
            req_shadowed,
        );
    }
}

fn step_js_control_flow<'tree>(
    node: Node<'tree>,
    next: usize,
    mode: JsImportWalkMode,
    req_shadowed: bool,
    ctx: &mut JsImportWalkCtx<'_>,
    stack: &mut Vec<JsImportEvent<'tree>>,
) {
    if matches!(mode, JsImportWalkMode::Root | JsImportWalkMode::RootBlock)
        && is_js_var_for_in(node)
        && let Some(left) = node.child_by_field_name("left")
    {
        let mut names = HashSet::new();
        collect_js_pattern_binding_names(left, ctx.src, &mut names);
        // `for (var x of/in ...)` leaves `x` unchanged when the iterable is empty.
        ctx.value_shadowed.extend(names);
    }
    if node.kind() == "for_statement"
        && let Some(init) = node.child_by_field_name("initializer")
        && matches!(
            init.kind(),
            "assignment_expression" | "await_expression" | "sequence_expression"
        )
    {
        extract_ts_using_stmt_bindings(
            init,
            false,
            req_shadowed,
            ctx.src,
            ctx.map,
            ctx.all,
            ctx.budget,
        );
    }
    let next_mode = match mode {
        JsImportWalkMode::AmbientModule if node.kind() == "statement_block" => {
            JsImportWalkMode::AmbientModule
        }
        JsImportWalkMode::NestedFn
        | JsImportWalkMode::TypeSubtree
        | JsImportWalkMode::AmbientModule => JsImportWalkMode::NestedFn,
        JsImportWalkMode::Root | JsImportWalkMode::RootBlock => JsImportWalkMode::RootBlock,
    };
    push_children_in_order(stack, node, next, next_mode, req_shadowed);
}

fn dispatch_js_import_visit<'tree>(
    entry: (Node<'tree>, usize, JsImportWalkMode, bool),
    ancestors: &[Node<'tree>],
    ctx: &mut JsImportWalkCtx<'_>,
    stack: &mut Vec<JsImportEvent<'tree>>,
) {
    let (node, depth, mode, mut req_shadowed) = entry;
    if mode == JsImportWalkMode::TypeSubtree {
        if node.kind() == "call_expression"
            && let Some(target) =
                extract_ts_import_dep_target_with_ancestors(node, Some(ancestors), ctx.src)
        {
            let _ = ctx
                .budget
                .try_insert_str(&mut ctx.local_discard, ctx.all, None, &target);
        }
        push_children_in_order(stack, node, depth + 1, mode, req_shadowed);
    } else if node.kind() == "method_definition" {
        let inner = req_shadowed
            || js_node_shadows_require_with_parent(node, ancestors.last().copied(), ctx.src);
        push_method_def_children(stack, node, depth, req_shadowed, inner);
    } else if matches!(
        node.kind(),
        "class" | "class_declaration" | "abstract_class_declaration"
    ) {
        if mode == JsImportWalkMode::Root
            && matches!(
                node.kind(),
                "class_declaration" | "abstract_class_declaration"
            )
        {
            record_js_root_decl_shadows(
                node,
                false,
                ctx.src,
                ctx.type_shadowed,
                ctx.value_shadowed,
            );
        }
        let inner = req_shadowed
            || js_node_shadows_require_with_parent(node, ancestors.last().copied(), ctx.src);
        push_class_children(stack, node, depth + 1, req_shadowed, inner);
    } else {
        if !req_shadowed && depth > 0 {
            req_shadowed =
                js_node_shadows_require_with_parent(node, ancestors.last().copied(), ctx.src);
        }
        step_js_import_node((node, depth, mode, req_shadowed), ancestors, ctx, stack);
    }
}

pub(super) fn extract_js_ts_imports_checked(root: Node<'_>, src: &[u8]) -> JsTsExtractedImports {
    let mut map = BTreeMap::new();
    let mut multi_set_map = BTreeMap::new();
    let mut type_map = BTreeMap::new();
    let mut type_shadowed = HashSet::new();
    let mut value_shadowed = HashSet::new();
    let mut all = BTreeSet::new();
    let mut budget = ImportBudget::default();
    let root_req_shadowed = js_root_shadows_require(root, src);
    let mut ctx = JsImportWalkCtx {
        src,
        map: &mut map,
        multi_map: &mut multi_set_map,
        type_map: &mut type_map,
        type_shadowed: &mut type_shadowed,
        value_shadowed: &mut value_shadowed,
        local_discard: BTreeMap::new(),
        all: &mut all,
        budget: &mut budget,
        using_seq_cache: HashMap::new(),
    };
    let mut ancestors = Vec::new();
    let mut stack = vec![JsImportEvent::Visit(
        root,
        0usize,
        JsImportWalkMode::Root,
        root_req_shadowed,
    )];
    while let Some(event) = stack.pop() {
        let (node, depth, mode, req_shadowed) = match event {
            JsImportEvent::PushAncestor(n) => {
                ancestors.push(n);
                continue;
            }
            JsImportEvent::PopAncestor => {
                ancestors.pop();
                continue;
            }
            JsImportEvent::Visit(n, d, m, rs) => (n, d, m, rs),
        };
        if ctx.budget.is_exhausted() {
            break;
        }
        if depth >= MAX_AST_DEPTH {
            ctx.budget.mark_exhausted();
            break;
        }
        let stack_before = stack.len();
        stack.push(JsImportEvent::PopAncestor);
        dispatch_js_import_visit(
            (node, depth, mode, req_shadowed),
            &ancestors,
            &mut ctx,
            &mut stack,
        );
        if stack.len() == stack_before + 1 {
            stack.pop();
        } else {
            ancestors.push(node);
        }
    }
    let multi_map = multi_set_map
        .into_iter()
        .map(|(k, set)| (k, set.into_iter().collect()))
        .collect();
    JsTsExtractedImports {
        map,
        multi_map,
        type_map,
        type_shadowed,
        value_shadowed,
        all,
        exhausted: budget.is_exhausted(),
    }
}

pub(super) fn extract_imports(
    root: Node<'_>,
    src: &[u8],
    map: &mut BTreeMap<String, String>,
    all: &mut BTreeSet<String>,
    budget: &mut ImportBudget,
) {
    let extracted = extract_js_ts_imports_checked(root, src);
    *map = extracted.map;
    for (k, v) in extracted.type_map {
        map.entry(k).or_insert(v);
    }
    *all = extracted.all;
    if extracted.exhausted {
        budget.mark_exhausted();
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/languages/js_ts_imports.rs"]
mod tests;
