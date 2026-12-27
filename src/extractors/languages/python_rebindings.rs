use std::collections::HashSet;

use tree_sitter::Node;

use super::python::{collect_py_import_rebindings, extract_type_alias_name};
use super::python_bindings::{first_python_comp_iter, is_python_comprehension_kind};
use super::python_class_scope::{collect_py_class_globals, extract_py_attr_path};
use super::python_rebindings_clauses::{collect_py_clause_rebindings, step_py_case_pattern};
use super::{MAX_AST_DEPTH, SymbolScopeId, node_text};

pub(super) enum PyTarget<'a> {
    Ident(&'a str),
    ImportIdent(&'a str),
    Path(Vec<&'a str>),
}

pub(super) type PyRebinding<'a, 'tree> = (SymbolScopeId, PyTarget<'a>, Node<'tree>);

pub(super) struct PyWalkCtx<'a, 'b, 'tree> {
    pub(super) src: &'a [u8],
    pub(super) scope: SymbolScopeId,
    pub(super) globals: &'b HashSet<&'a str>,
    pub(super) local_bound: &'b mut HashSet<&'a str>,
    pub(super) maybe_unbound: &'b mut HashSet<&'a str>,
    pub(super) in_cond_class: bool,
    pub(super) in_conditional: bool,
    pub(super) rebindings: &'b mut Vec<PyRebinding<'a, 'tree>>,
}

impl<'a, 'tree> PyWalkCtx<'a, '_, 'tree> {
    pub(super) fn target_scope(&self, name: &str) -> SymbolScopeId {
        if self.globals.contains(name) {
            SymbolScopeId::ROOT
        } else {
            self.scope
        }
    }

    pub(super) fn record_local_bound(&mut self, name: &'a str, is_delete: bool) {
        if (self.scope == SymbolScopeId::ROOT && !self.in_cond_class) || self.globals.contains(name)
        {
            return;
        }
        if is_delete {
            if self.in_conditional {
                if self.local_bound.contains(name) {
                    self.maybe_unbound.insert(name);
                }
            } else {
                self.local_bound.remove(name);
                self.maybe_unbound.remove(name);
            }
        } else if !self.in_conditional {
            self.local_bound.insert(name);
            self.maybe_unbound.remove(name);
        }
    }

    pub(super) fn push_ident(&mut self, name: &'a str, node: Node<'tree>) {
        self.record_local_bound(name, node.kind() == "delete_statement");
        if !self.in_cond_class || self.globals.contains(name) {
            self.rebindings
                .push((self.target_scope(name), PyTarget::Ident(name), node));
        }
    }

    pub(super) fn push_import(&mut self, name: &'a str, node: Node<'tree>) {
        self.record_local_bound(name, false);
        if !self.in_cond_class || self.globals.contains(name) {
            self.rebindings
                .push((self.target_scope(name), PyTarget::ImportIdent(name), node));
        }
    }

    fn push_attr_path(&mut self, path: Vec<&'a str>, owner: Node<'tree>) {
        let Some(&root_name) = path.first() else {
            return;
        };
        let is_global = self.globals.contains(root_name);
        let is_local = !is_global && self.local_bound.contains(root_name);
        let can_hit_root = is_global || !is_local || self.maybe_unbound.contains(root_name);
        let can_hit_local = is_local && !self.in_cond_class;
        if can_hit_local && can_hit_root {
            self.rebindings
                .push((self.scope, PyTarget::Path(path.clone()), owner));
            self.rebindings
                .push((SymbolScopeId::ROOT, PyTarget::Path(path), owner));
        } else if can_hit_root {
            self.rebindings
                .push((SymbolScopeId::ROOT, PyTarget::Path(path), owner));
        } else if can_hit_local {
            self.rebindings
                .push((self.scope, PyTarget::Path(path), owner));
        }
    }

    fn enter_except_aliases(&mut self, aliases: &[&'a str]) -> Vec<(&'a str, bool)> {
        if self.scope == SymbolScopeId::ROOT && !self.in_cond_class {
            return Vec::new();
        }
        aliases
            .iter()
            .copied()
            .filter(|name| !self.globals.contains(name))
            .map(|name| {
                let was_local = !self.local_bound.insert(name);
                self.maybe_unbound.remove(name);
                (name, was_local)
            })
            .collect()
    }

    fn exit_except_aliases(&mut self, saved: Vec<(&'a str, bool)>) {
        for (name, was_local) in saved.into_iter().rev() {
            if was_local {
                self.maybe_unbound.insert(name);
            } else {
                self.local_bound.remove(name);
                self.maybe_unbound.remove(name);
            }
        }
    }
}

pub(super) enum PyRebindStep<'a, 'tree> {
    Node(Node<'tree>, usize),
    Target(Node<'tree>, Node<'tree>, usize),
    CasePattern(Node<'tree>, Node<'tree>, usize),
    SetConditional(bool),
    EnterExceptAliases(Vec<&'a str>),
    PopExceptAliases,
}

pub(super) fn collect_py_targets<'tree>(
    root: Node<'tree>,
    owner: Node<'tree>,
    ctx: &mut PyWalkCtx<'_, '_, 'tree>,
) {
    run_py_rebind_stack(ctx, vec![PyRebindStep::Target(root, owner, 0)]);
}

fn step_py_rebind_target<'a, 'tree>(
    node: Node<'tree>,
    owner: Node<'tree>,
    d: usize,
    ctx: &mut PyWalkCtx<'a, '_, 'tree>,
    stack: &mut Vec<PyRebindStep<'a, 'tree>>,
) {
    match node.kind() {
        "identifier" => ctx.push_ident(node_text(node, ctx.src), owner),
        "attribute" => {
            if let Some(path) = extract_py_attr_path(node, ctx.src) {
                ctx.push_attr_path(path, owner);
            } else if let Some(obj) = node.child_by_field_name("object") {
                stack.push(PyRebindStep::Node(obj, d + 1));
            }
        }
        "subscript" => stack.push(PyRebindStep::Node(node, d + 1)),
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
            let start = stack.len();
            let mut cur = node.walk();
            for child in node.named_children(&mut cur) {
                stack.push(PyRebindStep::Target(child, owner, d + 1));
            }
            stack[start..].reverse();
        }
        _ => {}
    }
}

fn push_py_def_header_steps<'tree>(
    outer: Node<'tree>,
    def: Node<'tree>,
    next_d: usize,
    stack: &mut Vec<PyRebindStep<'_, 'tree>>,
) {
    let start = stack.len();
    if outer.kind() == "decorated_definition" {
        let mut cur = outer.walk();
        for child in outer.children(&mut cur) {
            if child.kind() == "decorator" {
                stack.push(PyRebindStep::Node(child, next_d));
            }
        }
    }
    if let Some(type_params) = def.child_by_field_name("type_parameters") {
        stack.push(PyRebindStep::Node(type_params, next_d));
    }
    match def.kind() {
        "function_definition" => {
            if let Some(params) = def.child_by_field_name("parameters") {
                let mut pcur = params.walk();
                for param in params.named_children(&mut pcur) {
                    if let Some(val) = param.child_by_field_name("value") {
                        stack.push(PyRebindStep::Node(val, next_d));
                    }
                    if let Some(ty) = param.child_by_field_name("type") {
                        stack.push(PyRebindStep::Node(ty, next_d));
                    }
                }
            }
            if let Some(ret) = def.child_by_field_name("return_type") {
                stack.push(PyRebindStep::Node(ret, next_d));
            }
        }
        "class_definition" => {
            if let Some(bases) = def.child_by_field_name("superclasses") {
                stack.push(PyRebindStep::Node(bases, next_d));
            }
        }
        _ => {}
    }
    stack[start..].reverse();
}

pub(super) fn collect_py_def_header_rebindings<'tree>(
    outer: Node<'tree>,
    def: Node<'tree>,
    ctx: &mut PyWalkCtx<'_, '_, 'tree>,
) {
    let mut stack = Vec::new();
    push_py_def_header_steps(outer, def, 0, &mut stack);
    run_py_rebind_stack(ctx, stack);
}

pub(super) fn collect_py_rebindings<'tree>(
    root: Node<'tree>,
    ctx: &mut PyWalkCtx<'_, '_, 'tree>,
    start_depth: usize,
) {
    run_py_rebind_stack(ctx, vec![PyRebindStep::Node(root, start_depth)]);
}

fn run_py_rebind_stack<'a, 'tree>(
    ctx: &mut PyWalkCtx<'a, '_, 'tree>,
    stack: Vec<PyRebindStep<'a, 'tree>>,
) {
    let mut pending_cond_classes: Vec<(Node<'tree>, usize)> = Vec::new();
    drain_py_rebind_stack(ctx, stack, &mut pending_cond_classes);
    while let Some((body, start_depth)) = pending_cond_classes.pop() {
        if start_depth > MAX_AST_DEPTH {
            continue;
        }
        let mut class_globals = HashSet::new();
        collect_py_class_globals(body, ctx.src, &mut class_globals);
        let mut local_bound = HashSet::new();
        let mut maybe_unbound = HashSet::new();
        let mut cond_ctx = PyWalkCtx {
            src: ctx.src,
            scope: SymbolScopeId::ROOT,
            globals: &class_globals,
            local_bound: &mut local_bound,
            maybe_unbound: &mut maybe_unbound,
            in_cond_class: true,
            in_conditional: false,
            rebindings: ctx.rebindings,
        };
        drain_py_rebind_stack(
            &mut cond_ctx,
            vec![PyRebindStep::Node(body, start_depth)],
            &mut pending_cond_classes,
        );
    }
}

fn drain_py_rebind_stack<'a, 'tree>(
    ctx: &mut PyWalkCtx<'a, '_, 'tree>,
    mut stack: Vec<PyRebindStep<'a, 'tree>>,
    pending_cond_classes: &mut Vec<(Node<'tree>, usize)>,
) {
    let mut except_saved: Vec<Vec<(&'a str, bool)>> = Vec::new();
    while let Some(step) = stack.pop() {
        match step {
            PyRebindStep::SetConditional(prev) => ctx.in_conditional = prev,
            PyRebindStep::EnterExceptAliases(aliases) => {
                except_saved.push(ctx.enter_except_aliases(&aliases));
            }
            PyRebindStep::PopExceptAliases => {
                if let Some(saved) = except_saved.pop() {
                    ctx.exit_except_aliases(saved);
                }
            }
            PyRebindStep::Node(node, d) if d <= MAX_AST_DEPTH => {
                step_py_rebind_node(node, d, ctx, &mut stack, pending_cond_classes);
            }
            PyRebindStep::Target(node, owner, d) if d <= MAX_AST_DEPTH => {
                step_py_rebind_target(node, owner, d, ctx, &mut stack);
            }
            PyRebindStep::CasePattern(node, owner, d) if d <= MAX_AST_DEPTH => {
                step_py_case_pattern(node, owner, d, ctx, &mut stack);
            }
            _ => {}
        }
    }
}

fn step_py_rebind_node<'a, 'tree>(
    node: Node<'tree>,
    d: usize,
    ctx: &mut PyWalkCtx<'a, '_, 'tree>,
    stack: &mut Vec<PyRebindStep<'a, 'tree>>,
    pending_cond_classes: &mut Vec<(Node<'tree>, usize)>,
) {
    match node.kind() {
        "function_definition" => {
            if let Some(name) = node.child_by_field_name("name") {
                ctx.push_ident(node_text(name, ctx.src), node);
            }
            push_py_def_header_steps(node, node, d + 1, stack);
        }
        "class_definition" => {
            if let Some(name) = node.child_by_field_name("name") {
                ctx.push_ident(node_text(name, ctx.src), node);
            }
            push_py_def_header_steps(node, node, d + 1, stack);
            if let Some(body) = node.child_by_field_name("body") {
                pending_cond_classes.push((body, d + 1));
            }
        }
        "decorated_definition" => {
            if let Some(def) = node.child_by_field_name("definition") {
                if let Some(name) = def.child_by_field_name("name") {
                    ctx.push_ident(node_text(name, ctx.src), node);
                }
                push_py_def_header_steps(node, def, d + 1, stack);
                if def.kind() == "class_definition"
                    && let Some(body) = def.child_by_field_name("body")
                {
                    pending_cond_classes.push((body, d + 1));
                }
            }
        }
        "lambda" => {
            if let Some(params) = node.child_by_field_name("parameters") {
                let mut pcur = params.walk();
                for param in params.named_children(&mut pcur) {
                    if let Some(val) = param.child_by_field_name("value") {
                        stack.push(PyRebindStep::Node(val, d + 1));
                    }
                }
            }
        }
        "type_alias_statement" => {
            if let Some(left) = node.child_by_field_name("left") {
                ctx.push_ident(extract_type_alias_name(left, ctx.src), node);
            }
            if let Some(right) = node.child_by_field_name("right") {
                stack.push(PyRebindStep::Node(right, d + 1));
            }
        }
        "import_statement" | "import_from_statement" | "future_import_statement" => {
            collect_py_import_rebindings(node, ctx);
        }
        "assignment" | "augmented_assignment" | "named_expression" => {
            collect_py_assign_like(node, d, stack);
        }
        "for_statement"
        | "delete_statement"
        | "as_pattern"
        | "except_clause"
        | "except_group_clause"
        | "case_clause" => collect_py_clause_rebindings(node, ctx, d, stack),
        "boolean_operator"
        | "conditional_expression"
        | "comparison_operator"
        | "assert_statement" => {
            push_py_short_circuit_rebindings(node, ctx.in_conditional, d, stack);
        }
        kind if is_python_comprehension_kind(kind) => {
            push_py_comp_rebindings(node, ctx.in_conditional, d, stack);
        }
        "if_statement" | "try_statement" | "with_statement" | "while_statement"
        | "match_statement" => {
            let prev = ctx.in_conditional;
            ctx.in_conditional = true;
            stack.push(PyRebindStep::SetConditional(prev));
            push_children_rev(node, d + 1, stack);
        }
        _ => push_children_rev(node, d + 1, stack),
    }
}

fn push_py_short_circuit_rebindings<'tree>(
    node: Node<'tree>,
    prev_cond: bool,
    d: usize,
    stack: &mut Vec<PyRebindStep<'_, 'tree>>,
) {
    let start = stack.len();
    match node.kind() {
        "boolean_operator" => {
            if let Some(left) = node.child_by_field_name("left") {
                stack.push(PyRebindStep::Node(left, d + 1));
            }
            if let Some(right) = node.child_by_field_name("right") {
                stack.push(PyRebindStep::SetConditional(true));
                stack.push(PyRebindStep::Node(right, d + 1));
                stack.push(PyRebindStep::SetConditional(prev_cond));
            }
        }
        "conditional_expression" => {
            let mut cur = node.walk();
            let exprs: Vec<Node<'tree>> = node
                .named_children(&mut cur)
                .filter(|c| c.kind() != "comment")
                .collect();
            if exprs.len() == 3 {
                stack.push(PyRebindStep::Node(exprs[1], d + 1));
                stack.push(PyRebindStep::SetConditional(true));
                stack.push(PyRebindStep::Node(exprs[0], d + 1));
                stack.push(PyRebindStep::Node(exprs[2], d + 1));
                stack.push(PyRebindStep::SetConditional(prev_cond));
            } else {
                stack.push(PyRebindStep::SetConditional(true));
                for expr in exprs {
                    stack.push(PyRebindStep::Node(expr, d + 1));
                }
                stack.push(PyRebindStep::SetConditional(prev_cond));
            }
        }
        "comparison_operator" | "assert_statement" => {
            let uncond_count = if node.kind() == "comparison_operator" {
                2usize
            } else {
                1usize
            };
            let mut cur = node.walk();
            let mut idx = 0usize;
            let mut entered_cond = false;
            for child in node.named_children(&mut cur) {
                if child.kind() == "comment" {
                    continue;
                }
                if idx == uncond_count {
                    stack.push(PyRebindStep::SetConditional(true));
                    entered_cond = true;
                }
                stack.push(PyRebindStep::Node(child, d + 1));
                idx += 1;
            }
            if entered_cond {
                stack.push(PyRebindStep::SetConditional(prev_cond));
            }
        }
        _ => {}
    }
    stack[start..].reverse();
}

fn push_py_comp_rebindings<'tree>(
    node: Node<'tree>,
    prev_cond: bool,
    d: usize,
    stack: &mut Vec<PyRebindStep<'_, 'tree>>,
) {
    let first = first_python_comp_iter(node);
    let start = stack.len();
    if let Some((_, right)) = first {
        stack.push(PyRebindStep::Node(right, d + 2));
    }
    stack.push(PyRebindStep::SetConditional(true));
    let mut cur = node.walk();
    for child in node.named_children(&mut cur) {
        if first.is_some_and(|(fid, _)| fid == child.id()) {
            let mut fcur = child.walk();
            for sub in child.named_children(&mut fcur) {
                if first.is_none_or(|(_, r)| r.id() != sub.id()) {
                    stack.push(PyRebindStep::Node(sub, d + 2));
                }
            }
        } else {
            stack.push(PyRebindStep::Node(child, d + 1));
        }
    }
    stack.push(PyRebindStep::SetConditional(prev_cond));
    stack[start..].reverse();
}

fn push_children_rev<'tree>(
    node: Node<'tree>,
    next_d: usize,
    stack: &mut Vec<PyRebindStep<'_, 'tree>>,
) {
    let start = stack.len();
    let mut cur = node.walk();
    for child in node.named_children(&mut cur) {
        stack.push(PyRebindStep::Node(child, next_d));
    }
    stack[start..].reverse();
}

fn collect_py_assign_like<'tree>(
    node: Node<'tree>,
    d: usize,
    stack: &mut Vec<PyRebindStep<'_, 'tree>>,
) {
    if node.kind() == "assignment" {
        let mut links = vec![node];
        let mut rhs = node.child_by_field_name("right");
        while let Some(next) = rhs
            && next.kind() == "assignment"
            && d + links.len() <= MAX_AST_DEPTH
        {
            links.push(next);
            rhs = next.child_by_field_name("right");
        }
        let tail_rhs = rhs.filter(|n| n.kind() != "assignment");
        let start = stack.len();
        if let Some(tail) = tail_rhs {
            stack.push(PyRebindStep::Node(tail, d + links.len()));
        }
        for (idx, assign) in links.into_iter().enumerate() {
            let step_d = d + idx + 1;
            // PEP 526 annotation-only `assignment` (`x: T`) has no runtime binding effect.
            if let Some(lhs) = assign.child_by_field_name("left") {
                if tail_rhs.is_some() {
                    stack.push(PyRebindStep::Target(lhs, assign, step_d));
                } else if lhs.kind() != "identifier" {
                    stack.push(PyRebindStep::Node(lhs, step_d));
                }
            }
            if let Some(ty) = assign.child_by_field_name("type") {
                stack.push(PyRebindStep::Node(ty, step_d));
            }
        }
        stack[start..].reverse();
        return;
    }
    let (lhs_field, rhs_field) = if node.kind() == "named_expression" {
        ("name", "value")
    } else {
        ("left", "right")
    };
    let lhs = node.child_by_field_name(lhs_field);
    let rhs = node.child_by_field_name(rhs_field);
    let lhs_first =
        node.kind() == "augmented_assignment" && lhs.is_some_and(|l| l.kind() != "identifier");
    let start = stack.len();
    if lhs_first && let Some(lhs) = lhs {
        stack.push(PyRebindStep::Target(lhs, node, d + 1));
    }
    if let Some(rhs) = rhs {
        stack.push(PyRebindStep::Node(rhs, d + 1));
    }
    if !lhs_first && let Some(lhs) = lhs {
        stack.push(PyRebindStep::Target(lhs, node, d + 1));
    }
    stack[start..].reverse();
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/languages/python_rebindings.rs"]
mod tests;
