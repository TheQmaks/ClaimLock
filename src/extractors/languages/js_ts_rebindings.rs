use std::borrow::Cow;
use std::collections::HashSet;

use tree_sitter::Node;

pub(super) use super::js_ts_decorators::JsModuleRebindCtx;
use super::js_ts_rebind_walk::{js_top_level_class_this, run_js_rebind_worklist};
use super::js_ts_using::{
    collect_ts_using_assignments, extract_js_static_subscript_key, member_expr_property,
};
use super::{MAX_AST_DEPTH, MAX_SYMBOL_NESTING_DEPTH, node_text};

pub(super) enum JsTarget<'a> {
    Ident(&'a str),
    DestructuredDecl(&'a str),
    Path(Vec<Cow<'a, str>>),
}

pub(super) type JsRebinding<'a, 'tree> = (JsTarget<'a>, Node<'tree>);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum JsExprScope {
    TopLevel,
    Block,
    StaticBlock,
}

#[derive(Clone, Copy)]
pub(super) struct JsAssignOwner<'tree> {
    pub(super) node: Node<'tree>,
    pub(super) is_using: bool,
}

impl<'tree> JsAssignOwner<'tree> {
    pub(super) const fn new(node: Node<'tree>, is_using: bool) -> Self {
        Self { node, is_using }
    }

    pub(super) const fn plain(node: Node<'tree>) -> Self {
        Self {
            node,
            is_using: false,
        }
    }
}

pub(super) enum JsRebindWork<'a, 'tree> {
    Expr {
        node: Node<'tree>,
        depth: usize,
        scope: JsExprScope,
        class_this: Option<&'a str>,
    },
    Class {
        node: Node<'tree>,
        depth: usize,
        scope: JsExprScope,
        outer_class_this: Option<&'a str>,
        own_class_this: Option<&'a str>,
        shadow_name: Option<&'a str>,
    },
    EnumBody {
        node: Node<'tree>,
        depth: usize,
        scope: JsExprScope,
        class_this: Option<&'a str>,
    },
    PatternExprs {
        node: Node<'tree>,
        depth: usize,
        scope: JsExprScope,
        class_this: Option<&'a str>,
    },
    AssignLhs {
        node: Node<'tree>,
        owner: JsAssignOwner<'tree>,
        depth: usize,
        scope: JsExprScope,
        class_this: Option<&'a str>,
    },
    PushShadow(&'a str),
    PopShadow,
}

struct JsShadowFrame<'a> {
    names: HashSet<&'a str>,
    is_simple_catch: bool,
}

#[derive(Default)]
pub(super) struct JsShadowStack<'a> {
    frames: Vec<JsShadowFrame<'a>>,
}

impl<'a> JsShadowStack<'a> {
    pub(super) fn push(&mut self, names: HashSet<&'a str>) {
        self.frames.push(JsShadowFrame {
            names,
            is_simple_catch: false,
        });
    }

    pub(super) fn push_simple_catch(&mut self, names: HashSet<&'a str>) {
        self.frames.push(JsShadowFrame {
            names,
            is_simple_catch: true,
        });
    }

    pub(super) fn pop(&mut self) {
        self.frames.pop();
    }

    pub(super) fn is_shadowed(&self, name: &str) -> bool {
        self.frames.iter().rev().any(|f| f.names.contains(name))
    }

    pub(super) fn is_annex_b_shadowed(&self, name: &str) -> bool {
        self.frames
            .iter()
            .rev()
            .any(|f| !f.is_simple_catch && f.names.contains(name))
    }
}

#[derive(Clone, Copy)]
pub(super) struct ExprStepCtx<'a, 'b> {
    pub(super) depth: usize,
    pub(super) scope: JsExprScope,
    pub(super) class_this: Option<&'a str>,
    pub(super) src: &'a [u8],
    pub(super) module: &'b JsModuleRebindCtx<'a>,
}

pub(super) fn push_expr<'a, 'tree>(
    stack: &mut Vec<JsRebindWork<'a, 'tree>>,
    node: Node<'tree>,
    depth: usize,
    scope: JsExprScope,
    class_this: Option<&'a str>,
) {
    stack.push(JsRebindWork::Expr {
        node,
        depth,
        scope,
        class_this,
    });
}

pub(super) fn push_lhs<'a, 'tree>(
    stack: &mut Vec<JsRebindWork<'a, 'tree>>,
    node: Node<'tree>,
    owner: JsAssignOwner<'tree>,
    depth: usize,
    scope: JsExprScope,
    class_this: Option<&'a str>,
) {
    stack.push(JsRebindWork::AssignLhs {
        node,
        owner,
        depth,
        scope,
        class_this,
    });
}

pub(super) fn first_non_comment_named_child(node: Node<'_>) -> Option<Node<'_>> {
    let mut cur = node.walk();
    node.named_children(&mut cur)
        .find(|c| c.kind() != "comment")
}

pub(super) fn is_js_callable_value(mut node: Node<'_>) -> bool {
    for _ in 0..MAX_AST_DEPTH {
        if matches!(
            node.kind(),
            "arrow_function" | "function_expression" | "generator_function"
        ) {
            return true;
        }
        let Some(inner) = unwrap_js_lhs_wrapper(node) else {
            return false;
        };
        node = inner;
    }
    false
}

pub(super) fn has_static_modifier(node: Node<'_>) -> bool {
    let mut cur = node.walk();
    node.children(&mut cur).any(|c| c.kind() == "static")
}

pub(super) fn collect_js_class_load_rebindings<'a, 'tree>(
    class_node: Node<'tree>,
    src: &'a [u8],
    module: &JsModuleRebindCtx<'a>,
    out: &mut Vec<JsRebinding<'a, 'tree>>,
) {
    let own_class_this = js_top_level_class_this(class_node, src);
    run_js_rebind_worklist(
        vec![JsRebindWork::Class {
            node: class_node,
            depth: 0,
            scope: JsExprScope::TopLevel,
            outer_class_this: None,
            own_class_this,
            shadow_name: None,
        }],
        src,
        module,
        out,
    );
}

pub(super) fn collect_js_enum_load_rebindings<'a, 'tree>(
    enum_body: Node<'tree>,
    src: &'a [u8],
    module: &JsModuleRebindCtx<'a>,
    out: &mut Vec<JsRebinding<'a, 'tree>>,
) {
    run_js_rebind_worklist(
        vec![JsRebindWork::EnumBody {
            node: enum_body,
            depth: 0,
            scope: JsExprScope::TopLevel,
            class_this: None,
        }],
        src,
        module,
        out,
    );
}

#[cfg(test)]
pub(super) fn collect_js_rebindings<'a, 'tree>(
    root: Node<'tree>,
    src: &'a [u8],
    out: &mut Vec<JsRebinding<'a, 'tree>>,
) {
    let module = JsModuleRebindCtx::from_node(root, src);
    collect_js_rebindings_with_ctx(root, src, &module, out);
}

/// Walks top-level JS/TS statements, control-flow blocks, and load-time expressions to collect
/// module-level rebindings (assignments, updates, `delete`, hoisted `var`, destructuring,
/// `for..in/of` targets, class static/heritage/computed-key initializers, and enum initializers)
/// while suppressing assignments to block- or static-block-shadowed locals.
pub(super) fn collect_js_rebindings_with_ctx<'a, 'tree>(
    root: Node<'tree>,
    src: &'a [u8],
    module: &JsModuleRebindCtx<'a>,
    out: &mut Vec<JsRebinding<'a, 'tree>>,
) {
    run_js_rebind_worklist(
        vec![JsRebindWork::Expr {
            node: root,
            depth: 0,
            scope: JsExprScope::TopLevel,
            class_this: None,
        }],
        src,
        module,
        out,
    );
}

pub(super) fn collect_js_assign_lhs<'a, 'tree>(
    root: Node<'tree>,
    src: &'a [u8],
    owner: Node<'tree>,
    module: &JsModuleRebindCtx<'a>,
    out: &mut Vec<JsRebinding<'a, 'tree>>,
) {
    run_js_rebind_worklist(
        vec![JsRebindWork::AssignLhs {
            node: root,
            owner: JsAssignOwner::new(owner, owner.kind() == "assignment_expression"),
            depth: 0,
            scope: JsExprScope::TopLevel,
            class_this: None,
        }],
        src,
        module,
        out,
    );
}

pub(super) fn unwrap_js_lhs_wrapper(node: Node<'_>) -> Option<Node<'_>> {
    match node.kind() {
        "parenthesized_expression"
        | "non_null_expression"
        | "as_expression"
        | "satisfies_expression" => {
            let mut cur = node.walk();
            node.named_children(&mut cur)
                .find(|c| c.kind() != "comment")
        }
        "type_assertion" => {
            let mut cur = node.walk();
            node.named_children(&mut cur)
                .filter(|c| c.kind() != "comment")
                .last()
        }
        _ => None,
    }
}

fn extract_js_member_path<'a>(
    mut node: Node<'_>,
    class_this: Option<&'a str>,
    src: &'a [u8],
) -> Option<(Vec<Cow<'a, str>>, bool)> {
    let mut rev: Vec<Cow<'a, str>> = Vec::new();
    let mut depth = 0usize;
    loop {
        if depth > MAX_SYMBOL_NESTING_DEPTH {
            return None;
        }
        if let Some(inner) = unwrap_js_lhs_wrapper(node) {
            node = inner;
            depth += 1;
            continue;
        }
        match node.kind() {
            "member_expression" => {
                let prop = member_expr_property(node)?;
                let prop_text = node_text(prop, src).trim();
                if prop_text.is_empty() {
                    return None;
                }
                rev.push(Cow::Borrowed(prop_text));
                node = node.child_by_field_name("object")?;
                depth += 1;
            }
            "subscript_expression" => {
                let index = node.child_by_field_name("index")?;
                let key = extract_js_static_subscript_key(index, src)?;
                rev.push(Cow::Owned(key));
                node = node.child_by_field_name("object")?;
                depth += 1;
            }
            _ => break,
        }
    }
    if rev.is_empty() {
        return None;
    }
    let (root, from_this) = if node.kind() == "identifier" {
        let root = node_text(node, src).trim();
        if root.is_empty() {
            return None;
        }
        (root, false)
    } else if node.kind() == "this" {
        (class_this?, true)
    } else {
        return None;
    };
    rev.push(Cow::Borrowed(root));
    rev.reverse();
    Some((rev, from_this))
}

pub(super) fn step_js_pattern_exprs<'a, 'tree>(
    node: Node<'tree>,
    depth: usize,
    scope: JsExprScope,
    class_this: Option<&'a str>,
    stack: &mut Vec<JsRebindWork<'a, 'tree>>,
) {
    match node.kind() {
        "assignment_pattern" | "object_assignment_pattern" => {
            if let Some(left) = node.child_by_field_name("left") {
                stack.push(JsRebindWork::PatternExprs {
                    node: left,
                    depth: depth + 1,
                    scope,
                    class_this,
                });
            }
            if let Some(right) = node.child_by_field_name("right") {
                push_expr(stack, right, depth + 1, scope, class_this);
            }
        }
        "pair_pattern" => {
            if let Some(key) = node.child_by_field_name("key")
                && key.kind() == "computed_property_name"
            {
                push_expr(stack, key, depth + 1, scope, class_this);
            }
            if let Some(val) = node.child_by_field_name("value") {
                stack.push(JsRebindWork::PatternExprs {
                    node: val,
                    depth: depth + 1,
                    scope,
                    class_this,
                });
            }
        }
        "array_pattern" | "object_pattern" | "rest_pattern" => {
            let mut cur = node.walk();
            for child in node.named_children(&mut cur) {
                stack.push(JsRebindWork::PatternExprs {
                    node: child,
                    depth: depth + 1,
                    scope,
                    class_this,
                });
            }
        }
        _ => {}
    }
}

pub(super) fn step_js_assign_lhs<'a, 'tree>(
    node: Node<'tree>,
    owner: JsAssignOwner<'tree>,
    ctx: ExprStepCtx<'a, '_>,
    shadows: &JsShadowStack<'a>,
    out: &mut Vec<JsRebinding<'a, 'tree>>,
    stack: &mut Vec<JsRebindWork<'a, 'tree>>,
) {
    let next = ctx.depth + 1;
    if let Some(inner) = unwrap_js_lhs_wrapper(node) {
        push_lhs(stack, inner, owner, next, ctx.scope, ctx.class_this);
        return;
    }
    match node.kind() {
        "identifier" | "shorthand_property_identifier_pattern" => {
            let name = node_text(node, ctx.src).trim();
            if !name.is_empty() && !shadows.is_shadowed(name) {
                let onode = owner.node;
                let is_destructured_root_decl = ctx.scope == JsExprScope::TopLevel
                    && ((onode.kind() == "variable_declarator"
                        && onode
                            .child_by_field_name("name")
                            .is_some_and(|n| n.kind() != "identifier"))
                        || (owner.is_using
                            && onode
                                .child_by_field_name("left")
                                .is_some_and(|n| n.kind() != "identifier")));
                let target = if is_destructured_root_decl {
                    JsTarget::DestructuredDecl(name)
                } else {
                    JsTarget::Ident(name)
                };
                out.push((target, onode));
            }
        }
        "member_expression" | "subscript_expression" => {
            if let Some((path, from_this)) = extract_js_member_path(node, ctx.class_this, ctx.src) {
                if from_this || !shadows.is_shadowed(path[0].as_ref()) {
                    out.push((JsTarget::Path(path), owner.node));
                }
            } else {
                let fields: &[&str] = if node.kind() == "subscript_expression" {
                    &["object", "index"]
                } else {
                    &["object"]
                };
                for field in fields {
                    if let Some(child) = node.child_by_field_name(field) {
                        push_expr(stack, child, next, ctx.scope, ctx.class_this);
                    }
                }
            }
        }
        "assignment_pattern" | "object_assignment_pattern" => {
            if let Some(left) = node.child_by_field_name("left") {
                push_lhs(stack, left, owner, next, ctx.scope, ctx.class_this);
            }
            if let Some(right) = node.child_by_field_name("right") {
                push_expr(stack, right, next, ctx.scope, ctx.class_this);
            }
        }
        "pair_pattern" => {
            if let Some(key) = node.child_by_field_name("key")
                && key.kind() == "computed_property_name"
            {
                push_expr(stack, key, next, ctx.scope, ctx.class_this);
            }
            if let Some(val) = node.child_by_field_name("value") {
                push_lhs(stack, val, owner, next, ctx.scope, ctx.class_this);
            }
        }
        "array_pattern" | "object_pattern" | "rest_pattern" => {
            let mut cur = node.walk();
            for child in node.named_children(&mut cur) {
                push_lhs(stack, child, owner, next, ctx.scope, ctx.class_this);
            }
        }
        _ if owner.node.kind() == "unary_expression" => {
            push_expr(stack, node, next, ctx.scope, ctx.class_this);
        }
        _ => {}
    }
}

pub(super) fn flush_js_rebindings(
    scope: super::SymbolScopeId,
    index: &mut super::CachedSymbolIndex,
    default_live_bindings: &HashSet<&str>,
    rebindings: Vec<JsRebinding<'_, '_>>,
) {
    if scope == super::SymbolScopeId::ROOT {
        for &name in default_live_bindings {
            if let Some(matches) = index.get(name)
                && matches.len() > 1
            {
                let extras: Vec<_> = matches[1..].to_vec();
                for extra in extras {
                    index.push(super::SymbolScopeId::ROOT, "default", extra);
                }
            }
        }
    }
    let mut seen_destructured_default = HashSet::new();
    for (target, node) in rebindings {
        match target {
            JsTarget::Ident(name) => {
                index.push_if_indexed(scope, name, node);
                if scope == super::SymbolScopeId::ROOT && default_live_bindings.contains(name) {
                    index.push_if_indexed(super::SymbolScopeId::ROOT, "default", node);
                }
            }
            JsTarget::DestructuredDecl(name) => {
                let had_named = scope == super::SymbolScopeId::ROOT && index.contains_key(name);
                index.push_if_indexed(scope, name, node);
                if scope == super::SymbolScopeId::ROOT
                    && default_live_bindings.contains(name)
                    && (had_named || !seen_destructured_default.insert(name))
                {
                    index.push_if_indexed(super::SymbolScopeId::ROOT, "default", node);
                }
            }
            JsTarget::Path(segs) => {
                index.push_if_indexed_path(scope, &segs, node);
                if segs.len() == 3 && segs[1] == "prototype" {
                    index.push_if_indexed_path(scope, &[segs[0].as_ref(), segs[2].as_ref()], node);
                }
            }
        }
    }
}

pub(super) fn collect_js_stmt_lexical_shadows<'a>(
    stmt: Node<'_>,
    src: &'a [u8],
    include_fns: bool,
    out: &mut HashSet<&'a str>,
) {
    match stmt.kind() {
        "lexical_declaration" | "using_declaration" => collect_js_decl_names_slices(stmt, src, out),
        "class_declaration" | "abstract_class_declaration" | "enum_declaration" => {
            if let Some(name) = stmt.child_by_field_name("name") {
                let t = node_text(name, src).trim();
                if !t.is_empty() {
                    out.insert(t);
                }
            }
        }
        "function_declaration" | "generator_function_declaration" if include_fns => {
            if let Some(name) = stmt.child_by_field_name("name") {
                let t = node_text(name, src).trim();
                if !t.is_empty() {
                    out.insert(t);
                }
            }
        }
        "expression_statement" => {
            for assign in collect_ts_using_assignments(stmt) {
                if let Some(left) = assign.child_by_field_name("left") {
                    collect_js_pattern_binding_slices(left, src, out);
                }
            }
        }
        _ => {}
    }
}

pub(super) fn collect_js_decl_names_slices<'a>(
    decl: Node<'_>,
    src: &'a [u8],
    out: &mut HashSet<&'a str>,
) {
    let mut cur = decl.walk();
    for child in decl.children(&mut cur) {
        if child.kind() == "variable_declarator"
            && let Some(name) = child.child_by_field_name("name")
        {
            collect_js_pattern_binding_slices(name, src, out);
        }
    }
}

pub(super) fn collect_js_pattern_binding_slices<'a>(
    root: Node<'_>,
    src: &'a [u8],
    out: &mut HashSet<&'a str>,
) {
    let mut stack = vec![(root, 0usize)];
    while let Some((node, d)) = stack.pop() {
        if d >= MAX_AST_DEPTH {
            continue;
        }
        match node.kind() {
            "identifier" | "shorthand_property_identifier_pattern" => {
                let t = node_text(node, src).trim();
                if !t.is_empty() {
                    out.insert(t);
                }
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

pub(super) fn push_js_var_decl_work<'a, 'tree>(
    decl: Node<'tree>,
    bind_names: bool,
    scope: JsExprScope,
    class_this: Option<&'a str>,
    depth: usize,
    stack: &mut Vec<JsRebindWork<'a, 'tree>>,
) {
    let mut cur = decl.walk();
    for child in decl.children(&mut cur) {
        if child.kind() != "variable_declarator" {
            continue;
        }
        if let Some(name) = child.child_by_field_name("name") {
            if bind_names {
                push_lhs(
                    stack,
                    name,
                    JsAssignOwner::plain(child),
                    depth + 1,
                    scope,
                    class_this,
                );
            } else {
                stack.push(JsRebindWork::PatternExprs {
                    node: name,
                    depth: depth + 1,
                    scope,
                    class_this,
                });
            }
        }
        if let Some(val) = child.child_by_field_name("value") {
            push_expr(stack, val, depth + 1, scope, class_this);
        }
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/languages/js_ts_rebindings.rs"]
mod tests;
