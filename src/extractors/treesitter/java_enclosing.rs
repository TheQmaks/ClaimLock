use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::sync::Arc;

use tree_sitter::Node;

use crate::errors::ClaimLockError;
use crate::extractors::languages::{MAX_AST_DEPTH, node_text};

use super::ParsedSource;
use super::cache::ExtractionBudget;
use super::deps::{DepWalkEvent, ast_depth_error};
use super::deps_budget::pop_parent;
use super::java_patterns::{
    JavaKeywordOffsets, JavaPatternCache, is_inside_java_instanceof_with_ancestors,
    plan_java_child_pattern_bindings,
};
use super::java_scope::{
    JavaTypeMembers, SharedNameSet, cached_direct_java_type_params, cached_java_body_members,
    cached_java_record_components, cached_java_type_members, is_java_type_body, is_java_type_decl,
    is_java_type_param_owner,
};

#[derive(Clone, Copy)]
pub(super) struct JavaScopeMark {
    members: Option<usize>,
    record_components: Option<usize>,
    type_params: Option<usize>,
    local_vars: Option<usize>,
    pattern_vars: Option<usize>,
    local_types: Option<usize>,
}

pub(super) fn enter_java_scope_event<'tree>(
    parsed: &ParsedSource,
    node: Node<'tree>,
    ancestors: Option<&[Node<'tree>]>,
    java: Option<&mut JavaEnclosingScope>,
    stack: &mut Vec<DepWalkEvent<'tree>>,
) -> (usize, usize) {
    let Some(j) = java else {
        return (0, 0);
    };
    let prev = (j.local_vars_len(), j.pattern_vars_len());
    if let Some(mark) = j.enter(parsed, node, ancestors) {
        stack.push(DepWalkEvent::PopJavaScope(mark));
    }
    prev
}

impl JavaScopeMark {
    pub(super) const fn patterns_only(prev_pats: usize) -> Self {
        Self {
            members: None,
            record_components: None,
            type_params: None,
            local_vars: None,
            pattern_vars: Some(prev_pats),
            local_types: None,
        }
    }

    pub(super) const fn locals_only(prev_locals: usize) -> Self {
        Self {
            members: None,
            record_components: None,
            type_params: None,
            local_vars: Some(prev_locals),
            pattern_vars: None,
            local_types: None,
        }
    }
}

#[derive(Debug, Default)]
struct JavaNameStack {
    counts: HashMap<Arc<str>, usize>,
    trail: Vec<Arc<str>>,
}

impl JavaNameStack {
    fn push(&mut self, name: &str) {
        if !name.is_empty() {
            let key = if let Some((existing, _)) = self.counts.get_key_value(name) {
                Arc::clone(existing)
            } else {
                Arc::<str>::from(name)
            };
            self.push_arc(key);
        }
    }

    fn push_arc(&mut self, name: Arc<str>) {
        *self.counts.entry(Arc::clone(&name)).or_insert(0) += 1;
        self.trail.push(name);
    }

    const fn len(&self) -> usize {
        self.trail.len()
    }

    const fn is_empty(&self) -> bool {
        self.trail.is_empty()
    }

    fn contains(&self, name: &str) -> bool {
        self.counts.contains_key(name)
    }

    fn truncate(&mut self, prev: usize) {
        let start = prev.min(self.trail.len());
        for name in self.trail.drain(start..) {
            if let Entry::Occupied(mut e) = self.counts.entry(name) {
                if *e.get() <= 1 {
                    e.remove();
                } else {
                    *e.get_mut() -= 1;
                }
            }
        }
    }
}

/// Incremental stack of enclosing Java type body members, record components, generic type
/// parameters, block-scoped local classes, and lexical local variables/parameters.
#[derive(Debug, Default)]
pub(super) struct JavaEnclosingScope {
    members: Vec<Arc<JavaTypeMembers>>,
    record_components: Vec<SharedNameSet>,
    type_params: Vec<SharedNameSet>,
    local_vars: JavaNameStack,
    pattern_vars: JavaNameStack,
    local_types: JavaNameStack,
}

impl JavaEnclosingScope {
    pub(super) fn build(
        parsed: &ParsedSource,
        sym_node: Node<'_>,
        target_label: &str,
    ) -> Result<Self, ClaimLockError> {
        let mut scope = Self::default();
        let src = parsed.source_bytes();
        let sym_start = sym_node.start_byte();
        let (mut cur, mut depth) = (sym_node.parent(), 0usize);
        while let Some(node) = cur {
            if depth > MAX_AST_DEPTH {
                return Err(ast_depth_error(target_label));
            }
            let parent = node.parent();
            scope.push_body_and_type_params(parsed, node, parent);
            if node.kind() == "enhanced_for_statement"
                && node
                    .child_by_field_name("body")
                    .is_some_and(|b| b.start_byte() <= sym_start && sym_start < b.end_byte())
                && let Some(n) = node.child_by_field_name("name")
            {
                scope.local_vars.push(node_text(n, src).trim());
            }
            scope.bind_local_vars(node, parent, None, src);
            scope.collect_prior_block_decls(node, src, sym_start);
            cur = parent;
            depth += 1;
        }
        Ok(scope)
    }

    pub(super) const fn is_empty(&self) -> bool {
        self.members.is_empty()
            && self.record_components.is_empty()
            && self.type_params.is_empty()
            && self.local_vars.is_empty()
            && self.pattern_vars.is_empty()
            && self.local_types.is_empty()
    }

    pub(super) const fn has_only_type_scopes(&self) -> bool {
        self.local_vars.is_empty() && self.pattern_vars.is_empty() && self.local_types.is_empty()
    }

    pub(super) const fn local_vars_len(&self) -> usize {
        self.local_vars.len()
    }

    pub(super) const fn pattern_vars_len(&self) -> usize {
        self.pattern_vars.len()
    }

    pub(super) fn push_local_var(&mut self, name: &str, is_pattern: bool) {
        if is_pattern {
            self.pattern_vars.push(name);
        } else {
            self.local_vars.push(name);
        }
    }

    pub(super) fn enter(
        &mut self,
        parsed: &ParsedSource,
        node: Node<'_>,
        ancestors: Option<&[Node<'_>]>,
    ) -> Option<JavaScopeMark> {
        let src = parsed.source_bytes();
        let (parent, _) = pop_parent(node, ancestors);
        let (prev_m, prev_rc, prev_tp) = (
            self.members.len(),
            self.record_components.len(),
            self.type_params.len(),
        );
        let is_record_params = node.kind() == "formal_parameters"
            && parent.is_some_and(|p| p.kind() == "record_declaration");
        let save_locals = is_java_local_scope_node(node.kind()) || is_record_params;
        let save_patterns = (save_locals && !is_java_pattern_flowing_stmt(node.kind()))
            || is_java_pattern_boundary(node.kind());
        if is_java_type_decl(node.kind())
            && parent.is_some_and(|p| {
                matches!(
                    p.kind(),
                    "block" | "constructor_body" | "switch_block_statement_group" | "switch_rule"
                )
            })
            && let Some(n) = node.child_by_field_name("name")
        {
            self.local_types.push(node_text(n, src).trim());
        }
        let (prev_vars, prev_pats, prev_types) = (
            self.local_vars.len(),
            self.pattern_vars.len(),
            self.local_types.len(),
        );
        self.push_body_and_type_params(parsed, node, parent);
        self.bind_local_vars(node, parent, ancestors, src);
        let mark = JavaScopeMark {
            members: (self.members.len() > prev_m).then_some(prev_m),
            record_components: (self.record_components.len() > prev_rc).then_some(prev_rc),
            type_params: (self.type_params.len() > prev_tp).then_some(prev_tp),
            local_vars: save_locals.then_some(prev_vars),
            pattern_vars: save_patterns.then_some(prev_pats),
            local_types: save_locals.then_some(prev_types),
        };
        (mark.members.is_some()
            || mark.record_components.is_some()
            || mark.type_params.is_some()
            || save_locals
            || save_patterns)
            .then_some(mark)
    }

    pub(super) fn pop(&mut self, mark: JavaScopeMark) {
        if let Some(n) = mark.members {
            self.members.truncate(n);
        }
        if let Some(n) = mark.record_components {
            self.record_components.truncate(n);
        }
        if let Some(n) = mark.type_params {
            self.type_params.truncate(n);
        }
        if let Some(n) = mark.local_vars {
            self.local_vars.truncate(n);
        }
        if let Some(n) = mark.pattern_vars {
            self.pattern_vars.truncate(n);
        }
        if let Some(n) = mark.local_types {
            self.local_types.truncate(n);
        }
    }

    fn push_body_and_type_params(
        &mut self,
        parsed: &ParsedSource,
        node: Node<'_>,
        parent: Option<Node<'_>>,
    ) {
        if (is_java_type_body(node.kind()) || node.kind() == "program")
            && let Some(members) = cached_java_body_members(parsed, node, parent)
        {
            self.members.push(members);
        }
        if is_java_type_body(node.kind()) {
            if node.kind() == "class_body"
                && let Some(parent) = parent
                && parent.kind() == "record_declaration"
                && let Some(set) = cached_java_record_components(parsed, parent)
            {
                self.record_components.push(set);
            }
        } else if node.kind() == "formal_parameters"
            && let Some(parent) = parent
            && parent.kind() == "record_declaration"
        {
            // JLS §6.3: record member types/declarations are in scope in the record header
            // component list (excluding `implements` superinterfaces).
            self.members.push(cached_java_type_members(parsed, parent));
        }
        if is_java_type_param_owner(node.kind())
            && let Some(set) = cached_direct_java_type_params(parsed, node)
        {
            self.type_params.push(set);
        }
    }

    fn collect_prior_block_decls(&mut self, node: Node<'_>, src: &[u8], sym_start: usize) {
        if node.kind() == "switch_block" {
            let mut cur = node.walk();
            for group in node.children(&mut cur) {
                if group.start_byte() >= sym_start {
                    break;
                }
                if group.kind() == "switch_block_statement_group" {
                    self.collect_prior_block_decls(group, src, sym_start);
                }
            }
            return;
        }
        if !matches!(
            node.kind(),
            "block" | "constructor_body" | "switch_block_statement_group" | "switch_rule"
        ) {
            return;
        }
        let mut cur = node.walk();
        for child in node.children(&mut cur) {
            if child.start_byte() >= sym_start {
                break;
            }
            if is_java_type_decl(child.kind())
                && let Some(n) = child.child_by_field_name("name")
            {
                self.local_types.push(node_text(n, src).trim());
            } else if child.kind() == "local_variable_declaration" {
                let mut vcur = child.walk();
                for sub in child.children(&mut vcur) {
                    if sub.kind() == "variable_declarator"
                        && let Some(n) = sub.child_by_field_name("name")
                    {
                        self.local_vars.push(node_text(n, src).trim());
                    }
                }
            }
        }
    }

    fn bind_local_vars(
        &mut self,
        node: Node<'_>,
        parent: Option<Node<'_>>,
        ancestors: Option<&[Node<'_>]>,
        src: &[u8],
    ) {
        match node.kind() {
            "variable_declarator"
                if parent.is_none_or(|p| {
                    !matches!(p.kind(), "field_declaration" | "constant_declaration")
                }) =>
            {
                if let Some(n) = node.child_by_field_name("name") {
                    self.local_vars.push(node_text(n, src).trim());
                }
            }
            "formal_parameter" | "catch_formal_parameter" | "resource" => {
                if let Some(n) = node.child_by_field_name("name") {
                    self.local_vars.push(node_text(n, src).trim());
                }
            }
            "spread_parameter" => {
                let mut cur = node.walk();
                if let Some(n) = node
                    .children(&mut cur)
                    .find(|c| c.kind() == "variable_declarator")
                    .and_then(|vd| vd.child_by_field_name("name"))
                {
                    self.local_vars.push(node_text(n, src).trim());
                }
            }
            "lambda_expression" => {
                if let Some(params) = node.child_by_field_name("parameters")
                    && params.kind() == "identifier"
                {
                    self.local_vars.push(node_text(params, src).trim());
                }
            }
            "inferred_parameters" => {
                let mut cur = node.walk();
                for c in node.children(&mut cur) {
                    if c.kind() == "identifier" {
                        self.local_vars.push(node_text(c, src).trim());
                    }
                }
            }
            "type_pattern" | "record_pattern_component"
                if !is_inside_java_instanceof_with_ancestors(node, ancestors) =>
            {
                let mut cur = node.walk();
                for c in node.children(&mut cur) {
                    if c.kind() == "identifier" {
                        self.pattern_vars.push(node_text(c, src).trim());
                    }
                }
            }
            _ => {}
        }
    }

    pub(super) fn has_method(&self, name: &str) -> bool {
        self.members.iter().any(|m| m.methods.contains(name))
            || self.record_components.iter().any(|rc| rc.contains(name))
    }

    pub(super) fn has_value(&self, name: &str) -> bool {
        self.local_vars.contains(name)
            || self.pattern_vars.contains(name)
            || self.members.iter().any(|m| m.fields.contains(name))
            || self.record_components.iter().any(|rc| rc.contains(name))
    }

    pub(super) fn has_type(&self, name: &str) -> bool {
        self.local_types.contains(name) || self.members.iter().any(|m| m.types.contains(name))
    }

    pub(super) fn has_type_param(&self, name: &str) -> bool {
        self.type_params.iter().any(|tp| tp.contains(name))
    }

    pub(super) fn has_type_or_type_param(&self, name: &str) -> bool {
        self.has_type(name) || self.has_type_param(name)
    }
}

fn is_java_local_scope_node(kind: &str) -> bool {
    matches!(
        kind,
        "block"
            | "constructor_body"
            | "method_declaration"
            | "constructor_declaration"
            | "compact_constructor_declaration"
            | "lambda_expression"
            | "for_statement"
            | "enhanced_for_statement"
            | "try_statement"
            | "try_with_resources_statement"
            | "catch_clause"
            | "if_statement"
            | "while_statement"
            | "do_statement"
            | "switch_expression"
            | "switch_block"
            | "switch_rule"
            | "class_body"
            | "enum_body"
            | "interface_body"
            | "annotation_type_body"
            | "record_declaration"
    )
}

pub(super) fn is_java_pattern_boundary(kind: &str) -> bool {
    kind == "switch_block_statement_group"
}

pub(super) fn is_java_pattern_flowing_stmt(kind: &str) -> bool {
    matches!(
        kind,
        "if_statement" | "while_statement" | "do_statement" | "for_statement"
    )
}

pub(super) struct JavaChildPushCtx<'a, 'src> {
    pub(super) src: &'src [u8],
    pub(super) kw: &'a JavaKeywordOffsets,
    pub(super) prev_local_len: usize,
    pub(super) prev_pat_len: usize,
    pub(super) pat_cache: &'a mut JavaPatternCache<'src>,
    pub(super) budget: &'a mut ExtractionBudget,
    pub(super) target_label: &'a str,
}

pub(super) fn bind_java_pattern_from_cache(
    pat_cache: &mut JavaPatternCache<'_>,
    expr_id: usize,
    when_true: bool,
    java: &mut JavaEnclosingScope,
    budget: &mut ExtractionBudget,
    target_label: &str,
) -> Result<(), ClaimLockError> {
    let Some(list) = pat_cache.get_list(expr_id, when_true) else {
        return Ok(());
    };
    let mut err = None;
    list.visit_each(|name| {
        if err.is_some() {
            return;
        }
        match pat_cache.intern(name, budget, target_label) {
            Ok(arc) => java.pattern_vars.push_arc(arc),
            Err(e) => err = Some(e),
        }
    });
    err.map_or(Ok(()), Err)
}

pub(super) fn bind_java_local_range(
    src: &[u8],
    start: usize,
    end: usize,
    java: &mut JavaEnclosingScope,
) {
    if let Some(bytes) = src.get(start..end)
        && let Ok(name) = std::str::from_utf8(bytes)
    {
        java.push_local_var(name.trim(), false);
    }
}

fn java_enhanced_for_bind(node: Node<'_>, src: &[u8]) -> Option<(usize, usize, usize)> {
    if node.kind() != "enhanced_for_statement" {
        return None;
    }
    let (n, body) = (
        node.child_by_field_name("name")?,
        node.child_by_field_name("body")?,
    );
    (!node_text(n, src).trim().is_empty()).then(|| (body.id(), n.start_byte(), n.end_byte()))
}

fn push_java_child_prefix(
    child_id: usize,
    plan: &super::java_patterns::JavaChildPatternPlan,
    java_for_bind: Option<&(usize, usize, usize)>,
    stack: &mut Vec<DepWalkEvent<'_>>,
) -> bool {
    if let Some((start_id, expr_id, when_true)) = plan.scope_start
        && child_id == start_id
    {
        stack.push(DepWalkEvent::BindJavaPattern(expr_id, when_true));
    }
    let child_pat = plan
        .child
        .iter()
        .flatten()
        .find(|(id, _, _)| *id == child_id)
        .copied();
    if let Some((_, expr_id, when_true)) = child_pat {
        stack.push(DepWalkEvent::BindJavaPattern(expr_id, when_true));
    }
    if let Some(&(body_id, start, end)) = java_for_bind
        && child_id == body_id
    {
        stack.push(DepWalkEvent::BindJavaLocalRange(start, end));
    }
    child_pat.is_some()
}

pub(super) fn push_java_dep_children<'tree>(
    ctx: &mut JavaChildPushCtx<'_, '_>,
    node: Node<'tree>,
    depth: usize,
    stack: &mut Vec<DepWalkEvent<'tree>>,
) -> Result<(), ClaimLockError> {
    let kind = node.kind();
    let unqual_java_name_id = (kind == "method_invocation"
        && node.child_by_field_name("object").is_none())
    .then(|| node.child_by_field_name("name").map(|n| n.id()))
    .flatten();
    let plan = plan_java_child_pattern_bindings(
        node,
        ctx.src,
        ctx.kw,
        ctx.pat_cache,
        ctx.budget,
        ctx.target_label,
    )?;
    let java_for_bind = java_enhanced_for_bind(node, ctx.src);
    let is_loop = matches!(kind, "while_statement" | "do_statement" | "for_statement");
    let if_branch_ids = (kind == "if_statement").then(|| {
        (
            node.child_by_field_name("consequence").map(|n| n.id()),
            node.child_by_field_name("alternative").map(|n| n.id()),
        )
    });
    let twr_body_id = (kind == "try_with_resources_statement")
        .then(|| node.child_by_field_name("body").map(|n| n.id()))
        .flatten();
    let start = stack.len();
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        let child_id = child.id();
        let has_child_pats = push_java_child_prefix(child_id, &plan, java_for_bind.as_ref(), stack);
        let event = if unqual_java_name_id == Some(child_id) {
            DepWalkEvent::EnterJavaCallName(child, depth + 1)
        } else {
            DepWalkEvent::Enter(child, depth + 1)
        };
        stack.push(event);
        if has_child_pats
            || if_branch_ids.is_some_and(|(c, a)| c == Some(child_id) || a == Some(child_id))
        {
            stack.push(DepWalkEvent::PopJavaScope(JavaScopeMark::patterns_only(
                ctx.prev_pat_len,
            )));
        }
        if twr_body_id == Some(child_id) {
            stack.push(DepWalkEvent::PopJavaScope(JavaScopeMark::locals_only(
                ctx.prev_local_len,
            )));
        }
    }
    if is_loop {
        stack.push(DepWalkEvent::PopJavaScope(JavaScopeMark::patterns_only(
            ctx.prev_pat_len,
        )));
    }
    if let Some((expr_id, when_true)) = plan.after_node {
        stack.push(DepWalkEvent::BindJavaPattern(expr_id, when_true));
    }
    stack[start..].reverse();
    Ok(())
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/treesitter/java_enclosing.rs"]
mod tests;
