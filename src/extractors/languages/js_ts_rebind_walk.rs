use std::collections::HashSet;

use tree_sitter::Node;

use super::js_ts_decorators::{
    ambiguous_block_labeled_fn, collect_js_param_decorators, collect_js_static_block_shadows,
    is_annex_b_hoistable_fn, is_js_block_container, is_js_rebinding_barrier,
};
use super::js_ts_rebindings::{
    ExprStepCtx, JsAssignOwner, JsExprScope, JsModuleRebindCtx, JsRebindWork, JsRebinding,
    JsShadowStack, JsTarget, collect_js_decl_names_slices, collect_js_pattern_binding_slices,
    collect_js_stmt_lexical_shadows, has_static_modifier, push_expr, push_js_var_decl_work,
    push_lhs, step_js_assign_lhs, step_js_pattern_exprs,
};
use super::js_ts_using::{
    collect_seq_or_await_items, collect_ts_using_assignments, has_js_lexical_for_kind,
    is_js_var_for_in, is_ts_using_assignment,
};
use super::{MAX_AST_DEPTH, node_text};

pub(super) fn js_top_level_class_this<'a>(class_node: Node<'_>, src: &'a [u8]) -> Option<&'a str> {
    if let Some(name) = class_node.child_by_field_name("name") {
        let text = node_text(name, src).trim();
        if !text.is_empty() {
            return Some(text);
        }
    }
    if class_node.parent().is_some_and(|p| {
        p.kind() == "export_statement" && {
            let mut cur = p.walk();
            p.children(&mut cur).any(|c| c.kind() == "default")
        }
    }) {
        return Some("default");
    }
    None
}

pub(super) fn run_js_rebind_worklist<'a, 'tree>(
    mut stack: Vec<JsRebindWork<'a, 'tree>>,
    src: &'a [u8],
    module: &JsModuleRebindCtx<'a>,
    out: &mut Vec<JsRebinding<'a, 'tree>>,
) {
    let mut shadows = JsShadowStack::default();
    while let Some(item) = stack.pop() {
        match item {
            JsRebindWork::PushShadow(name) => shadows.push(HashSet::from([name])),
            JsRebindWork::PopShadow => shadows.pop(),
            JsRebindWork::Expr {
                node,
                depth,
                scope,
                class_this,
            } if depth <= MAX_AST_DEPTH => {
                let ctx = ExprStepCtx {
                    depth,
                    scope,
                    class_this,
                    src,
                    module,
                };
                step_js_expr(node, ctx, &mut shadows, out, &mut stack);
            }
            JsRebindWork::Class {
                node,
                depth,
                scope,
                outer_class_this,
                own_class_this,
                shadow_name,
            } if depth <= MAX_AST_DEPTH => {
                push_js_class_work(
                    node,
                    depth,
                    scope,
                    outer_class_this,
                    own_class_this,
                    shadow_name,
                    &mut stack,
                );
            }
            JsRebindWork::EnumBody {
                node,
                depth,
                scope,
                class_this,
            } if depth <= MAX_AST_DEPTH => {
                push_js_enum_work(node, depth, scope, class_this, &mut stack);
            }
            JsRebindWork::PatternExprs {
                node,
                depth,
                scope,
                class_this,
            } if depth <= MAX_AST_DEPTH => {
                step_js_pattern_exprs(node, depth, scope, class_this, &mut stack);
            }
            JsRebindWork::AssignLhs {
                node,
                owner,
                depth,
                scope,
                class_this,
            } if depth <= MAX_AST_DEPTH => {
                let ctx = ExprStepCtx {
                    depth,
                    scope,
                    class_this,
                    src,
                    module,
                };
                step_js_assign_lhs(node, owner, ctx, &shadows, out, &mut stack);
            }
            _ => {}
        }
    }
}

fn push_js_class_work<'a, 'tree>(
    class_node: Node<'tree>,
    depth: usize,
    scope: JsExprScope,
    outer_class_this: Option<&'a str>,
    own_class_this: Option<&'a str>,
    shadow_name: Option<&'a str>,
    stack: &mut Vec<JsRebindWork<'a, 'tree>>,
) {
    let mut decorators = Vec::new();
    let mut heritages = Vec::new();
    let mut bodies = Vec::new();
    let mut cur = class_node.walk();
    for child in class_node.children(&mut cur) {
        match child.kind() {
            "decorator" => decorators.push(child),
            "class_heritage" => heritages.push(child),
            "class_body" => bodies.push(child),
            _ => {}
        }
    }
    if shadow_name.is_some() {
        stack.push(JsRebindWork::PopShadow);
    }
    let body_start = stack.len();
    for body in bodies {
        let mut bcur = body.walk();
        for member in body.children(&mut bcur) {
            push_js_class_member_work(
                member,
                depth + 2,
                scope,
                outer_class_this,
                own_class_this,
                stack,
            );
        }
    }
    if let Some(name) = shadow_name {
        if stack.len() == body_start {
            stack.pop();
        } else {
            stack.push(JsRebindWork::PushShadow(name));
        }
    }
    // `extends` heritage and decorators evaluate in the outer scope, before inner class name binding.
    for heritage in heritages {
        push_expr(stack, heritage, depth + 1, scope, outer_class_this);
    }
    for dec in decorators {
        push_expr(stack, dec, depth + 1, scope, outer_class_this);
    }
}

fn push_js_class_member_work<'a, 'tree>(
    member: Node<'tree>,
    depth: usize,
    scope: JsExprScope,
    outer_class_this: Option<&'a str>,
    own_class_this: Option<&'a str>,
    stack: &mut Vec<JsRebindWork<'a, 'tree>>,
) {
    match member.kind() {
        "class_static_block" => push_expr(
            stack,
            member,
            depth,
            JsExprScope::StaticBlock,
            own_class_this,
        ),
        "decorator" => push_expr(stack, member, depth, scope, outer_class_this),
        "public_field_definition" | "field_definition" => {
            push_js_member_decorators_and_computed_name(
                member,
                depth,
                scope,
                outer_class_this,
                stack,
            );
            if has_static_modifier(member)
                && let Some(val) = member.child_by_field_name("value")
            {
                push_expr(stack, val, depth + 1, scope, own_class_this);
            }
        }
        "method_definition" => {
            push_js_member_decorators_and_computed_name(
                member,
                depth,
                scope,
                outer_class_this,
                stack,
            );
        }
        _ => {}
    }
}

fn push_js_member_decorators_and_computed_name<'a, 'tree>(
    member: Node<'tree>,
    depth: usize,
    scope: JsExprScope,
    outer_class_this: Option<&'a str>,
    stack: &mut Vec<JsRebindWork<'a, 'tree>>,
) {
    let mut cur = member.walk();
    for sub in member.children(&mut cur) {
        if sub.kind() == "decorator" {
            push_expr(stack, sub, depth + 1, scope, outer_class_this);
        }
    }
    if member.kind() == "method_definition"
        && let Some(params) = member.child_by_field_name("parameters")
    {
        for dec in collect_js_param_decorators(params) {
            push_expr(stack, dec, depth + 3, scope, outer_class_this);
        }
    }
    if let Some(name) = member
        .child_by_field_name("name")
        .or_else(|| member.child_by_field_name("property"))
        && name.kind() == "computed_property_name"
    {
        push_expr(stack, name, depth + 1, scope, outer_class_this);
    }
}

fn push_js_enum_work<'a, 'tree>(
    enum_body: Node<'tree>,
    depth: usize,
    scope: JsExprScope,
    class_this: Option<&'a str>,
    stack: &mut Vec<JsRebindWork<'a, 'tree>>,
) {
    let mut cur = enum_body.walk();
    for child in enum_body.children(&mut cur) {
        match child.kind() {
            "enum_assignment" => {
                if let Some(name) = child.child_by_field_name("name")
                    && name.kind() == "computed_property_name"
                {
                    push_expr(stack, name, depth + 2, scope, class_this);
                }
                if let Some(val) = child.child_by_field_name("value") {
                    push_expr(stack, val, depth + 2, scope, class_this);
                }
            }
            "computed_property_name" => push_expr(stack, child, depth + 1, scope, class_this),
            _ => {}
        }
    }
}

fn push_assign_work<'a, 'tree>(
    node: Node<'tree>,
    is_using: bool,
    depth: usize,
    ctx: ExprStepCtx<'a, '_>,
    stack: &mut Vec<JsRebindWork<'a, 'tree>>,
) {
    let next = depth + 1;
    if let Some(lhs) = node.child_by_field_name("left") {
        if ctx.scope == JsExprScope::TopLevel || !is_using {
            let owner = JsAssignOwner::new(node, is_using);
            push_lhs(stack, lhs, owner, next, ctx.scope, ctx.class_this);
        } else {
            stack.push(JsRebindWork::PatternExprs {
                node: lhs,
                depth: next,
                scope: ctx.scope,
                class_this: ctx.class_this,
            });
        }
    }
    if let Some(rhs) = node.child_by_field_name("right") {
        push_expr(stack, rhs, next, ctx.scope, ctx.class_this);
    }
}

fn step_js_expr<'a, 'tree>(
    node: Node<'tree>,
    ctx: ExprStepCtx<'a, '_>,
    shadows: &mut JsShadowStack<'a>,
    out: &mut Vec<JsRebinding<'a, 'tree>>,
    stack: &mut Vec<JsRebindWork<'a, 'tree>>,
) {
    let next = ctx.depth + 1;
    match node.kind() {
        "assignment_expression" | "augmented_assignment_expression" => {
            let is_using = node.kind() == "assignment_expression" && is_ts_using_assignment(node);
            push_assign_work(node, is_using, ctx.depth, ctx, stack);
        }
        "sequence_expression" | "await_expression" => {
            for (child, d, is_using) in collect_seq_or_await_items(node, ctx.depth)
                .into_iter()
                .rev()
            {
                if child.kind() == "assignment_expression" {
                    push_assign_work(child, is_using, d, ctx, stack);
                } else {
                    push_expr(stack, child, d, ctx.scope, ctx.class_this);
                }
            }
        }
        "update_expression" | "unary_expression"
            if node.kind() == "update_expression"
                || node
                    .child_by_field_name("operator")
                    .is_some_and(|op| op.kind() == "delete") =>
        {
            if let Some(arg) = node.child_by_field_name("argument") {
                let owner = JsAssignOwner::plain(node);
                push_lhs(stack, arg, owner, next, ctx.scope, ctx.class_this);
            }
        }
        "class_static_block" => push_js_static_block_scope(node, ctx, shadows, stack),
        "statement_block" => push_js_block_scope(node, ctx, shadows, stack),
        "switch_body" => push_js_switch_body_scope(node, ctx, shadows, stack),
        "catch_clause" => push_js_catch_scope(node, ctx, shadows, stack),
        "for_statement" => push_js_for_stmt_scope(node, ctx, shadows, stack),
        "for_in_statement" => push_js_for_in_work(node, ctx, shadows, stack),
        "variable_declaration" | "lexical_declaration" | "using_declaration" => {
            let bind_names = if node.kind() == "variable_declaration" {
                ctx.scope != JsExprScope::StaticBlock
            } else {
                ctx.scope == JsExprScope::TopLevel
            };
            push_js_var_decl_work(
                node,
                bind_names,
                ctx.scope,
                ctx.class_this,
                ctx.depth,
                stack,
            );
        }
        "function_declaration"
        | "generator_function_declaration"
        | "class_declaration"
        | "abstract_class_declaration"
        | "class"
        | "enum_declaration" => step_js_decl_expr(node, ctx, shadows, out, stack),
        "expression_statement"
            if ctx.scope != JsExprScope::StaticBlock && !ctx.module.is_strict =>
        {
            step_js_expr_stmt(node, ctx, shadows, out, stack);
        }
        k if is_js_rebinding_barrier(k) => {}
        k => {
            let next_scope = if ctx.scope == JsExprScope::TopLevel && is_js_block_container(k) {
                JsExprScope::Block
            } else {
                ctx.scope
            };
            let mut cur = node.walk();
            for child in node.named_children(&mut cur) {
                if child.kind() != "comment" {
                    push_expr(stack, child, next, next_scope, ctx.class_this);
                }
            }
        }
    }
}

fn step_js_expr_stmt<'a, 'tree>(
    node: Node<'tree>,
    ctx: ExprStepCtx<'a, '_>,
    shadows: &JsShadowStack<'a>,
    out: &mut Vec<JsRebinding<'a, 'tree>>,
    stack: &mut Vec<JsRebindWork<'a, 'tree>>,
) {
    if let Some((ident, fn_node)) = ambiguous_block_labeled_fn(node, ctx.src) {
        if !ctx.module.top_lexical.contains(ident) && !shadows.is_annex_b_shadowed(ident) {
            out.push((JsTarget::Ident(ident), fn_node));
        }
        return;
    }
    let next = ctx.depth + 1;
    let mut cur = node.walk();
    for child in node.named_children(&mut cur) {
        if child.kind() != "comment" {
            push_expr(stack, child, next, ctx.scope, ctx.class_this);
        }
    }
}

fn step_js_decl_expr<'a, 'tree>(
    node: Node<'tree>,
    ctx: ExprStepCtx<'a, '_>,
    shadows: &JsShadowStack<'a>,
    out: &mut Vec<JsRebinding<'a, 'tree>>,
    stack: &mut Vec<JsRebindWork<'a, 'tree>>,
) {
    let next = ctx.depth + 1;
    match node.kind() {
        "function_declaration" | "generator_function_declaration" => {
            if ctx.scope == JsExprScope::Block
                && !ctx.module.is_strict
                && is_annex_b_hoistable_fn(node)
                && let Some(name) = node.child_by_field_name("name")
            {
                let ident = node_text(name, ctx.src).trim();
                if !ident.is_empty()
                    && !ctx.module.top_lexical.contains(ident)
                    && !shadows.is_annex_b_shadowed(ident)
                {
                    out.push((JsTarget::Ident(ident), node));
                }
            }
        }
        "class_declaration" | "abstract_class_declaration" | "class" => {
            let is_top_decl = ctx.scope == JsExprScope::TopLevel
                && (matches!(
                    node.kind(),
                    "class_declaration" | "abstract_class_declaration"
                ) || node
                    .parent()
                    .is_some_and(|p| p.kind() == "export_statement"));
            let own_class_this = is_top_decl
                .then(|| js_top_level_class_this(node, ctx.src))
                .flatten();
            let shadow_name = (node.kind() == "class" && !is_top_decl)
                .then(|| node.child_by_field_name("name"))
                .flatten()
                .map(|n| node_text(n, ctx.src).trim())
                .filter(|s| !s.is_empty());
            stack.push(JsRebindWork::Class {
                node,
                depth: next,
                scope: ctx.scope,
                outer_class_this: ctx.class_this,
                own_class_this,
                shadow_name,
            });
        }
        "enum_declaration" => {
            if let Some(body) = node.child_by_field_name("body") {
                stack.push(JsRebindWork::EnumBody {
                    node: body,
                    depth: next,
                    scope: ctx.scope,
                    class_this: ctx.class_this,
                });
            }
        }
        _ => {}
    }
}

fn push_shadow_if_nonempty<'a>(
    frame: HashSet<&'a str>,
    shadows: &mut JsShadowStack<'a>,
    stack: &mut Vec<JsRebindWork<'a, '_>>,
) {
    if !frame.is_empty() {
        stack.push(JsRebindWork::PopShadow);
        shadows.push(frame);
    }
}

fn push_js_static_block_scope<'a, 'tree>(
    node: Node<'tree>,
    ctx: ExprStepCtx<'a, '_>,
    shadows: &mut JsShadowStack<'a>,
    stack: &mut Vec<JsRebindWork<'a, 'tree>>,
) {
    let Some(body) = node.child_by_field_name("body") else {
        return;
    };
    let mut frame = HashSet::new();
    collect_js_static_block_shadows(body, ctx.src, &mut frame);
    push_shadow_if_nonempty(frame, shadows, stack);
    let mut cur = body.walk();
    for child in body.named_children(&mut cur) {
        push_expr(
            stack,
            child,
            ctx.depth + 2,
            JsExprScope::StaticBlock,
            ctx.class_this,
        );
    }
}

fn collect_js_block_stmt_shadows<'a>(
    stmt: Node<'_>,
    ctx: ExprStepCtx<'a, '_>,
    include_fns: bool,
    frame: &mut HashSet<&'a str>,
) {
    collect_js_stmt_lexical_shadows(stmt, ctx.src, include_fns, frame);
    if !include_fns
        && matches!(
            stmt.kind(),
            "function_declaration" | "generator_function_declaration"
        )
        && let Some(name) = stmt.child_by_field_name("name")
    {
        let t = node_text(name, ctx.src).trim();
        if !t.is_empty() && (!is_annex_b_hoistable_fn(stmt) || ctx.module.top_lexical.contains(t)) {
            frame.insert(t);
        }
    }
}

fn push_js_block_scope<'a, 'tree>(
    node: Node<'tree>,
    ctx: ExprStepCtx<'a, '_>,
    shadows: &mut JsShadowStack<'a>,
    stack: &mut Vec<JsRebindWork<'a, 'tree>>,
) {
    let mut frame = HashSet::new();
    let include_fns = ctx.scope == JsExprScope::StaticBlock || ctx.module.is_strict;
    let mut cur = node.walk();
    for child in node.named_children(&mut cur) {
        collect_js_block_stmt_shadows(child, ctx, include_fns, &mut frame);
    }
    push_shadow_if_nonempty(frame, shadows, stack);
    let next_scope = if ctx.scope == JsExprScope::TopLevel {
        JsExprScope::Block
    } else {
        ctx.scope
    };
    let mut child_cur = node.walk();
    for child in node.named_children(&mut child_cur) {
        push_expr(stack, child, ctx.depth + 1, next_scope, ctx.class_this);
    }
}

fn push_js_switch_body_scope<'a, 'tree>(
    node: Node<'tree>,
    ctx: ExprStepCtx<'a, '_>,
    shadows: &mut JsShadowStack<'a>,
    stack: &mut Vec<JsRebindWork<'a, 'tree>>,
) {
    let mut frame = HashSet::new();
    let include_fns = ctx.scope == JsExprScope::StaticBlock || ctx.module.is_strict;
    let mut cur = node.walk();
    for case_node in node.named_children(&mut cur) {
        if matches!(case_node.kind(), "switch_case" | "switch_default") {
            let mut sc = case_node.walk();
            for stmt in case_node.named_children(&mut sc) {
                collect_js_block_stmt_shadows(stmt, ctx, include_fns, &mut frame);
            }
        }
    }
    push_shadow_if_nonempty(frame, shadows, stack);
    let next_scope = if ctx.scope == JsExprScope::TopLevel {
        JsExprScope::Block
    } else {
        ctx.scope
    };
    let mut child_cur = node.walk();
    for child in node.named_children(&mut child_cur) {
        push_expr(stack, child, ctx.depth + 1, next_scope, ctx.class_this);
    }
}

fn push_js_catch_scope<'a, 'tree>(
    node: Node<'tree>,
    ctx: ExprStepCtx<'a, '_>,
    shadows: &mut JsShadowStack<'a>,
    stack: &mut Vec<JsRebindWork<'a, 'tree>>,
) {
    let mut frame = HashSet::new();
    let param = node.child_by_field_name("parameter");
    let is_simple_catch = param.is_some_and(|p| p.kind() == "identifier");
    if let Some(p) = param {
        collect_js_pattern_binding_slices(p, ctx.src, &mut frame);
    }
    if !frame.is_empty() {
        stack.push(JsRebindWork::PopShadow);
        if is_simple_catch {
            shadows.push_simple_catch(frame);
        } else {
            shadows.push(frame);
        }
    }
    let next_scope = if ctx.scope == JsExprScope::TopLevel {
        JsExprScope::Block
    } else {
        ctx.scope
    };
    if let Some(p) = param {
        stack.push(JsRebindWork::PatternExprs {
            node: p,
            depth: ctx.depth + 1,
            scope: next_scope,
            class_this: ctx.class_this,
        });
    }
    if let Some(body) = node.child_by_field_name("body") {
        push_expr(stack, body, ctx.depth + 1, next_scope, ctx.class_this);
    }
}

fn push_js_for_stmt_scope<'a, 'tree>(
    node: Node<'tree>,
    ctx: ExprStepCtx<'a, '_>,
    shadows: &mut JsShadowStack<'a>,
    stack: &mut Vec<JsRebindWork<'a, 'tree>>,
) {
    let mut frame = HashSet::new();
    if let Some(init) = node.child_by_field_name("initializer") {
        if matches!(init.kind(), "lexical_declaration" | "using_declaration") {
            collect_js_decl_names_slices(init, ctx.src, &mut frame);
        } else {
            for assign in collect_ts_using_assignments(init) {
                if let Some(left) = assign.child_by_field_name("left") {
                    collect_js_pattern_binding_slices(left, ctx.src, &mut frame);
                }
            }
        }
    }
    push_shadow_if_nonempty(frame, shadows, stack);
    let next_scope = if ctx.scope == JsExprScope::TopLevel {
        JsExprScope::Block
    } else {
        ctx.scope
    };
    let mut cur = node.walk();
    for child in node.named_children(&mut cur) {
        push_expr(stack, child, ctx.depth + 1, next_scope, ctx.class_this);
    }
}

fn push_js_for_in_work<'a, 'tree>(
    node: Node<'tree>,
    ctx: ExprStepCtx<'a, '_>,
    shadows: &mut JsShadowStack<'a>,
    stack: &mut Vec<JsRebindWork<'a, 'tree>>,
) {
    let next = ctx.depth + 1;
    let is_local_decl = has_js_lexical_for_kind(node)
        || (ctx.scope == JsExprScope::StaticBlock && is_js_var_for_in(node));
    if is_local_decl && let Some(left) = node.child_by_field_name("left") {
        let mut frame = HashSet::new();
        collect_js_pattern_binding_slices(left, ctx.src, &mut frame);
        push_shadow_if_nonempty(frame, shadows, stack);
    }
    let body_scope = if ctx.scope == JsExprScope::StaticBlock {
        JsExprScope::StaticBlock
    } else {
        JsExprScope::Block
    };
    if let Some(left) = node.child_by_field_name("left") {
        if is_local_decl {
            stack.push(JsRebindWork::PatternExprs {
                node: left,
                depth: next,
                scope: body_scope,
                class_this: ctx.class_this,
            });
        } else {
            push_lhs(
                stack,
                left,
                JsAssignOwner::plain(node),
                next,
                ctx.scope,
                ctx.class_this,
            );
        }
    }
    for field in ["right", "body"] {
        if let Some(child) = node.child_by_field_name(field) {
            push_expr(stack, child, next, body_scope, ctx.class_this);
        }
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/languages/js_ts_rebind_walk.rs"]
mod tests;
