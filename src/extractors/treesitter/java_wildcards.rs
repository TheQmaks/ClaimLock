use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use tree_sitter::Node;

use crate::errors::ClaimLockError;
use crate::extractors::languages::{MAX_AST_DEPTH, SymbolMatch, node_text};

use super::dep_positions::is_non_import_ident_pos_with_ancestors;
use super::deps::ast_depth_error;
use super::deps_budget::{DepAncestorState, pop_parent};
use super::java_enclosing::{is_java_pattern_boundary, is_java_pattern_flowing_stmt};
use super::java_patterns::{
    JavaKeywordOffsets, JavaPatternCache, is_inside_java_instanceof_with_ancestors,
    plan_java_child_pattern_bindings,
};
use super::java_scope::{
    JavaTypeMembers, SharedNameSet, cached_java_body_members, cached_java_record_components,
    cached_java_type_members, collect_enclosing_java_members,
    collect_enclosing_java_record_components, collect_enclosing_java_type_params,
    dot_chain_root_ident, is_chained_java_field_access, is_java_module_type_ident,
    is_java_package_prefix_in_field_access, is_java_type_body, is_java_type_decl,
    is_java_type_param_owner, java_has_super_child, java_is_qualified_this,
    split_java_method_reference, visit_direct_java_type_params,
};
use super::noise::JAVA_LANG_BUILTINS;
use super::{ExtractionBudget, ParsedSource};

pub(super) fn retain_java_wildcard_imports(
    parsed: &ParsedSource,
    sym: &SymbolMatch<'_>,
    target_label: &str,
    budget: &mut ExtractionBudget,
    deps: &mut BTreeSet<String>,
) -> Result<(), ClaimLockError> {
    let wildcards = parsed.java_wildcards();
    if wildcards.is_empty() {
        return Ok(());
    }
    let enclosing_members = collect_enclosing_java_members(parsed, sym.node, target_label)?;
    let enclosing_type_params = collect_enclosing_java_type_params(parsed, sym.node, target_label)?;
    let enclosing_record_components =
        collect_enclosing_java_record_components(parsed, sym.node, target_label)?;
    let scope = JavaWildcardScope {
        java_type_imports: parsed.java_type_imports(),
        java_static_imports: parsed.java_static_imports(),
        top_level_types: parsed.java_top_level_types(),
        enclosing_members: &enclosing_members,
        enclosing_record_components: &enclosing_record_components,
        enclosing_type_params: &enclosing_type_params,
    };
    let (has_unresolved_type, has_unresolved_static_call) =
        scan_java_wildcard_usage(parsed, sym, &scope, target_label, budget)?;
    for (wildcard, is_static_class_wildcard) in wildcards {
        if has_unresolved_type || (*is_static_class_wildcard && has_unresolved_static_call) {
            deps.insert(format!("import:{wildcard}"));
        }
    }
    Ok(())
}

#[derive(Default)]
struct ScopedNames<'a> {
    counts: HashMap<&'a str, usize>,
    trail: Vec<&'a str>,
}

impl<'a> ScopedNames<'a> {
    fn push(&mut self, name: &'a str) {
        *self.counts.entry(name).or_insert(0) += 1;
        self.trail.push(name);
    }

    fn len(&self) -> usize {
        self.trail.len()
    }

    fn truncate(&mut self, prev_len: usize) {
        let start = prev_len.min(self.trail.len());
        for name in self.trail.drain(start..) {
            if let Entry::Occupied(mut entry) = self.counts.entry(name) {
                if *entry.get() <= 1 {
                    entry.remove();
                } else {
                    *entry.get_mut() -= 1;
                }
            }
        }
    }

    fn contains(&self, name: &str) -> bool {
        self.counts.contains_key(name)
    }
}

#[derive(Default)]
struct LexicalJavaState<'a> {
    type_params: ScopedNames<'a>,
    local_vars: ScopedNames<'a>,
    pattern_vars: ScopedNames<'a>,
    local_types: ScopedNames<'a>,
    record_components: Vec<SharedNameSet>,
    nested_members: Vec<Arc<JavaTypeMembers>>,
}

enum WildcardWalkEvent<'tree, 'src> {
    Enter(Node<'tree>, usize),
    PopAncestor,
    PopTypeParams(usize),
    PopLocalVars(usize),
    PopPatternVars(usize),
    PopLocalTypes(usize),
    BindLocalVar(&'src str),
    BindPatternVar(&'src str),
    BindPatternExpr(usize, bool),
    PopRecordComponents(usize),
    PopNestedMembers(usize),
}

struct JavaWildcardScope<'a> {
    java_type_imports: &'a BTreeMap<String, String>,
    java_static_imports: &'a BTreeMap<String, Vec<String>>,
    top_level_types: &'a HashSet<String>,
    enclosing_members: &'a [Arc<JavaTypeMembers>],
    enclosing_record_components: &'a [SharedNameSet],
    enclosing_type_params: &'a [Arc<HashSet<String>>],
}

impl JavaWildcardScope<'_> {
    fn has_local_type(&self, state: &LexicalJavaState<'_>, name: &str) -> bool {
        self.top_level_types.contains(name)
            || state.local_types.contains(name)
            || self
                .enclosing_members
                .iter()
                .chain(&state.nested_members)
                .any(|m| m.types.contains(name))
    }

    fn has_local_method(&self, state: &LexicalJavaState<'_>, name: &str) -> bool {
        self.enclosing_members
            .iter()
            .chain(&state.nested_members)
            .any(|m| m.methods.contains(name))
    }

    fn has_local_field(&self, state: &LexicalJavaState<'_>, name: &str) -> bool {
        self.enclosing_members
            .iter()
            .chain(&state.nested_members)
            .any(|m| m.fields.contains(name))
    }

    fn has_record_component(&self, state: &LexicalJavaState<'_>, name: &str) -> bool {
        self.enclosing_record_components
            .iter()
            .chain(&state.record_components)
            .any(|set| set.contains(name))
    }

    fn has_value_shadow(&self, state: &LexicalJavaState<'_>, name: &str) -> bool {
        self.has_local_field(state, name)
            || state.local_vars.contains(name)
            || state.pattern_vars.contains(name)
            || self.has_record_component(state, name)
    }

    fn has_enclosing_type_param(&self, name: &str) -> bool {
        self.enclosing_type_params
            .iter()
            .any(|set| set.contains(name))
    }
}

fn is_java_local_var_scope(kind: &str) -> bool {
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
            | "record_declaration"
    )
}

fn push_java_local_var_bindings<'tree, 'src>(
    node: Node<'tree>,
    ancestors: Option<&[Node<'tree>]>,
    src: &'src [u8],
    stack: &mut Vec<WildcardWalkEvent<'tree, 'src>>,
) {
    match node.kind() {
        "variable_declarator"
            if pop_parent(node, ancestors).0.is_none_or(|p| {
                !matches!(p.kind(), "field_declaration" | "constant_declaration")
            }) =>
        {
            if let Some(name_node) = node.child_by_field_name("name") {
                let name = node_text(name_node, src).trim();
                if !name.is_empty() {
                    stack.push(WildcardWalkEvent::BindLocalVar(name));
                }
            }
        }
        "formal_parameter" | "catch_formal_parameter" | "resource" => {
            if let Some(name_node) = node.child_by_field_name("name") {
                let name = node_text(name_node, src).trim();
                if !name.is_empty() {
                    stack.push(WildcardWalkEvent::BindLocalVar(name));
                }
            }
        }
        "inferred_parameters" => {
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                if child.kind() == "identifier" {
                    let name = node_text(child, src).trim();
                    if !name.is_empty() {
                        stack.push(WildcardWalkEvent::BindLocalVar(name));
                    }
                }
            }
        }
        "type_pattern" | "record_pattern_component"
            if !is_inside_java_instanceof_with_ancestors(node, ancestors) =>
        {
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                if child.kind() == "identifier" {
                    let name = node_text(child, src).trim();
                    if !name.is_empty() {
                        stack.push(WildcardWalkEvent::BindPatternVar(name));
                    }
                }
            }
        }
        _ => {}
    }
}

struct WildcardWalkCtx<'a, 'src> {
    src: &'src [u8],
    kw: &'a JavaKeywordOffsets,
    pat_cache: &'a mut JavaPatternCache<'src>,
    budget: &'a mut ExtractionBudget,
    target_label: &'a str,
}

fn push_java_children_with_scoped_bindings<'tree, 'src>(
    ctx: &mut WildcardWalkCtx<'_, 'src>,
    node: Node<'tree>,
    depth: usize,
    prev_local_len: usize,
    prev_pat_len: usize,
    stack: &mut Vec<WildcardWalkEvent<'tree, 'src>>,
) -> Result<(), ClaimLockError> {
    let kind = node.kind();
    let plan = plan_java_child_pattern_bindings(
        node,
        ctx.src,
        ctx.kw,
        ctx.pat_cache,
        ctx.budget,
        ctx.target_label,
    )?;
    let body_local_bind = if kind == "enhanced_for_statement"
        && let (Some(n), Some(body)) = (
            node.child_by_field_name("name"),
            node.child_by_field_name("body"),
        ) {
        let name = node_text(n, ctx.src).trim();
        (!name.is_empty()).then_some((body.id(), name))
    } else if kind == "lambda_expression"
        && let (Some(params), Some(body)) = (
            node.child_by_field_name("parameters"),
            node.child_by_field_name("body"),
        )
        && params.kind() == "identifier"
    {
        let name = node_text(params, ctx.src).trim();
        (!name.is_empty()).then_some((body.id(), name))
    } else {
        None
    };
    let if_ids = (kind == "if_statement").then(|| {
        (
            node.child_by_field_name("consequence").map(|n| n.id()),
            node.child_by_field_name("alternative").map(|n| n.id()),
        )
    });
    let twr_body = (kind == "try_with_resources_statement")
        .then(|| node.child_by_field_name("body").map(|n| n.id()))
        .flatten();
    let is_loop = matches!(kind, "while_statement" | "do_statement" | "for_statement");
    let start = stack.len();
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        let cid = child.id();
        if let Some((sid, expr_id, when_true)) = plan.scope_start
            && cid == sid
        {
            stack.push(WildcardWalkEvent::BindPatternExpr(expr_id, when_true));
        }
        let child_pat = plan
            .child
            .iter()
            .flatten()
            .find(|(id, _, _)| *id == cid)
            .copied();
        if let Some((_, expr_id, when_true)) = child_pat {
            stack.push(WildcardWalkEvent::BindPatternExpr(expr_id, when_true));
        }
        if let Some((body_id, name)) = body_local_bind
            && cid == body_id
        {
            stack.push(WildcardWalkEvent::BindLocalVar(name));
        }
        stack.push(WildcardWalkEvent::Enter(child, depth + 1));
        if child_pat.is_some() || if_ids.is_some_and(|(c, a)| c == Some(cid) || a == Some(cid)) {
            stack.push(WildcardWalkEvent::PopPatternVars(prev_pat_len));
        }
        if twr_body == Some(cid) {
            stack.push(WildcardWalkEvent::PopLocalVars(prev_local_len));
        }
    }
    if is_loop {
        stack.push(WildcardWalkEvent::PopPatternVars(prev_pat_len));
    }
    if let Some((expr_id, when_true)) = plan.after_node {
        stack.push(WildcardWalkEvent::BindPatternExpr(expr_id, when_true));
    }
    stack[start..].reverse();
    Ok(())
}

fn enter_nested_java_scopes<'tree, 'src>(
    parsed: &'src ParsedSource,
    sym_root_id: usize,
    node: Node<'tree>,
    ancestors: Option<&[Node<'tree>]>,
    state: &mut LexicalJavaState<'src>,
    stack: &mut Vec<WildcardWalkEvent<'tree, 'src>>,
) {
    let src = parsed.source_bytes();
    let (parent, _) = pop_parent(node, ancestors);
    if is_java_type_decl(node.kind())
        && parent.is_some_and(|p| {
            matches!(
                p.kind(),
                "block" | "constructor_body" | "switch_block_statement_group" | "switch_rule"
            )
        })
        && let Some(n) = node.child_by_field_name("name")
    {
        let name = node_text(n, src).trim();
        if !name.is_empty() {
            state.local_types.push(name);
        }
    }
    if is_java_local_var_scope(node.kind()) {
        stack.push(WildcardWalkEvent::PopLocalVars(state.local_vars.len()));
        if !is_java_pattern_flowing_stmt(node.kind()) {
            stack.push(WildcardWalkEvent::PopPatternVars(state.pattern_vars.len()));
        }
        stack.push(WildcardWalkEvent::PopLocalTypes(state.local_types.len()));
    } else if is_java_pattern_boundary(node.kind()) {
        stack.push(WildcardWalkEvent::PopPatternVars(state.pattern_vars.len()));
    }
    if node.id() != sym_root_id {
        if is_java_type_param_owner(node.kind()) {
            let prev_len = state.type_params.len();
            collect_direct_java_type_params(node, src, &mut state.type_params);
            if state.type_params.len() > prev_len {
                stack.push(WildcardWalkEvent::PopTypeParams(prev_len));
            }
        }
        if is_java_type_body(node.kind()) {
            if let Some(members) = cached_java_body_members(parsed, node, parent) {
                stack.push(WildcardWalkEvent::PopNestedMembers(
                    state.nested_members.len(),
                ));
                state.nested_members.push(members);
            }
            if node.kind() == "class_body"
                && let Some(parent) = parent
                && parent.kind() == "record_declaration"
                && let Some(set) = cached_java_record_components(parsed, parent)
            {
                stack.push(WildcardWalkEvent::PopRecordComponents(
                    state.record_components.len(),
                ));
                state.record_components.push(set);
            }
        } else if node.kind() == "formal_parameters"
            && let Some(parent) = parent
            && parent.kind() == "record_declaration"
        {
            stack.push(WildcardWalkEvent::PopLocalVars(state.local_vars.len()));
            let members = cached_java_type_members(parsed, parent);
            stack.push(WildcardWalkEvent::PopNestedMembers(
                state.nested_members.len(),
            ));
            state.nested_members.push(members);
        }
    }
    push_java_local_var_bindings(node, ancestors, src, stack);
}

fn scan_java_wildcard_usage(
    parsed: &ParsedSource,
    sym: &SymbolMatch<'_>,
    scope: &JavaWildcardScope<'_>,
    target_label: &str,
    budget: &mut ExtractionBudget,
) -> Result<(bool, bool), ClaimLockError> {
    let src = parsed.source_bytes();
    let mut state = LexicalJavaState::default();
    let mut pat_cache = JavaPatternCache::new();
    let mut has_unresolved_type = false;
    let mut has_unresolved_static_call = false;
    let mut stack: Vec<WildcardWalkEvent<'_, '_>> = Vec::new();
    let mut walk_ctx = WildcardWalkCtx {
        src,
        kw: parsed.java_keyword_offsets(),
        pat_cache: &mut pat_cache,
        budget,
        target_label,
    };

    for root in sym
        .prefix_nodes
        .iter()
        .copied()
        .chain(std::iter::once(sym.node))
    {
        let mut ancestors = DepAncestorState::new(&[root]);
        stack.clear();
        stack.push(WildcardWalkEvent::Enter(root, 0));
        while let Some(event) = stack.pop() {
            match event {
                WildcardWalkEvent::PopAncestor => ancestors.pop(),
                WildcardWalkEvent::PopTypeParams(prev) => state.type_params.truncate(prev),
                WildcardWalkEvent::PopLocalVars(prev) => state.local_vars.truncate(prev),
                WildcardWalkEvent::PopPatternVars(prev) => state.pattern_vars.truncate(prev),
                WildcardWalkEvent::PopLocalTypes(prev) => state.local_types.truncate(prev),
                WildcardWalkEvent::BindLocalVar(name) => state.local_vars.push(name),
                WildcardWalkEvent::BindPatternVar(name) => state.pattern_vars.push(name),
                WildcardWalkEvent::BindPatternExpr(expr_id, when_true) => {
                    if let Some(list) = walk_ctx.pat_cache.get_list(expr_id, when_true) {
                        list.visit_each(|name| state.pattern_vars.push(name));
                    }
                }
                WildcardWalkEvent::PopRecordComponents(prev) => {
                    state.record_components.truncate(prev);
                }
                WildcardWalkEvent::PopNestedMembers(prev) => state.nested_members.truncate(prev),
                WildcardWalkEvent::Enter(node, depth) => {
                    if depth > MAX_AST_DEPTH {
                        return Err(ast_depth_error(target_label));
                    }
                    walk_ctx.budget.charge_visits(1, walk_ctx.target_label)?;
                    let prev_local_len = state.local_vars.len();
                    let prev_pat_len = state.pattern_vars.len();
                    let anc = ancestors.slice();
                    enter_nested_java_scopes(
                        parsed,
                        sym.node.id(),
                        node,
                        anc,
                        &mut state,
                        &mut stack,
                    );
                    let (node_type, node_static) =
                        inspect_java_wildcard_node(node, anc, parsed, scope, &state);
                    has_unresolved_type |= node_type;
                    has_unresolved_static_call |= node_static;
                    if has_unresolved_type && has_unresolved_static_call {
                        return Ok((true, true));
                    }
                    if node.child_count() > 0 {
                        ancestors.push(node);
                        stack.push(WildcardWalkEvent::PopAncestor);
                    }
                    push_java_children_with_scoped_bindings(
                        &mut walk_ctx,
                        node,
                        depth,
                        prev_local_len,
                        prev_pat_len,
                        &mut stack,
                    )?;
                }
            }
        }
    }
    Ok((has_unresolved_type, has_unresolved_static_call))
}

fn inspect_java_annotation_wildcard(
    node: Node<'_>,
    src: &[u8],
    scope: &JavaWildcardScope<'_>,
    state: &LexicalJavaState<'_>,
) -> bool {
    node.child_by_field_name("name").is_some_and(|name_node| {
        let req_upper = name_node.kind() == "scoped_identifier";
        dot_chain_has_unresolved_java_type(name_node, src, scope, state, false, req_upper)
    })
}

fn inspect_java_wildcard_node(
    node: Node<'_>,
    ancestors: Option<&[Node<'_>]>,
    parsed: &ParsedSource,
    scope: &JavaWildcardScope<'_>,
    state: &LexicalJavaState<'_>,
) -> (bool, bool) {
    let src = parsed.source_bytes();
    let parent = || pop_parent(node, ancestors).0;
    match node.kind() {
        "type_identifier"
            if !is_non_import_ident_pos_with_ancestors(node, ancestors, src, Some(parsed))
                && parent().is_none_or(|p| p.kind() != "type_parameter") =>
        {
            let name = node_text(node, src).trim();
            let req_upper = parent().is_some_and(|p| p.kind() == "scoped_type_identifier");
            (
                name != "var" && is_unresolved_java_type_root(name, scope, state, req_upper),
                false,
            )
        }
        "method_invocation" => {
            if let Some(obj) = node.child_by_field_name("object") {
                let allow_val = !java_has_super_child(node) && !java_is_qualified_this(obj);
                (
                    dot_chain_has_unresolved_java_type(obj, src, scope, state, allow_val, true),
                    false,
                )
            } else if let Some(name_node) = node.child_by_field_name("name") {
                let name = node_text(name_node, src).trim();
                (
                    false,
                    !name.is_empty()
                        && !scope.java_static_imports.contains_key(name)
                        && !scope.has_local_method(state, name)
                        && !scope.has_record_component(state, name),
                )
            } else {
                (false, false)
            }
        }
        "field_access" => {
            let allow_val = !java_has_super_child(node) && !java_is_qualified_this(node);
            (
                !is_chained_java_field_access(node, parent())
                    && node.child_by_field_name("object").is_some_and(|obj| {
                        dot_chain_has_unresolved_java_type(obj, src, scope, state, allow_val, true)
                    }),
                false,
            )
        }
        "method_reference" => (
            split_java_method_reference(node).is_some_and(|(lhs, rhs)| {
                let allow_val = node_text(rhs, src).trim() != "new";
                dot_chain_has_unresolved_java_type(lhs, src, scope, state, allow_val, true)
            }),
            false,
        ),
        "marker_annotation" | "annotation" => (
            inspect_java_annotation_wildcard(node, src, scope, state),
            false,
        ),
        "identifier"
            if parent().is_some_and(|p| p.kind() == "record_pattern")
                || is_java_module_type_ident(node, ancestors) =>
        {
            let name = node_text(node, src).trim();
            let req_upper = parent().is_none_or(|p| p.kind() != "record_pattern");
            (
                is_unresolved_java_type_root(name, scope, state, req_upper),
                false,
            )
        }
        "identifier"
            if !is_non_import_ident_pos_with_ancestors(node, ancestors, src, Some(parsed))
                && !is_java_non_static_ident_parent(node, ancestors, src) =>
        {
            let name = node_text(node, src).trim();
            (
                false,
                !name.is_empty()
                    && !scope.java_static_imports.contains_key(name)
                    && !scope.has_value_shadow(state, name),
            )
        }
        _ => (false, false),
    }
}

fn dot_chain_has_unresolved_java_type(
    node: Node<'_>,
    src: &[u8],
    scope: &JavaWildcardScope<'_>,
    state: &LexicalJavaState<'_>,
    allow_value_shadow: bool,
    require_uppercase: bool,
) -> bool {
    dot_chain_root_ident(node, src).is_some_and(|root_name| {
        (!allow_value_shadow || !scope.has_value_shadow(state, root_name))
            && is_unresolved_java_type_root(root_name, scope, state, require_uppercase)
    })
}

fn is_unresolved_java_type_root(
    name: &str,
    scope: &JavaWildcardScope<'_>,
    state: &LexicalJavaState<'_>,
    require_uppercase: bool,
) -> bool {
    !name.is_empty()
        && (!require_uppercase || name.chars().next().is_some_and(|c| !c.is_lowercase()))
        && !scope.java_type_imports.contains_key(name)
        && !scope.java_static_imports.contains_key(name)
        && !JAVA_LANG_BUILTINS.contains(&name)
        && !scope.has_local_type(state, name)
        && !state.type_params.contains(name)
        && !scope.has_enclosing_type_param(name)
}

fn is_java_non_static_ident_parent(
    node: Node<'_>,
    ancestors: Option<&[Node<'_>]>,
    src: &[u8],
) -> bool {
    let (Some(parent), _) = pop_parent(node, ancestors) else {
        return false;
    };
    let id = node.id();
    match parent.kind() {
        "method_invocation" => {
            parent
                .child_by_field_name("name")
                .is_some_and(|n| n.id() == id)
                || (java_has_super_child(parent)
                    && parent
                        .child_by_field_name("object")
                        .is_some_and(|n| n.id() == id))
        }
        "method_reference" => split_java_method_reference(parent).is_some_and(|(lhs, rhs)| {
            rhs.id() == id || (lhs.id() == id && node_text(rhs, src).trim() == "new")
        }),
        "field_access" => {
            parent
                .child_by_field_name("object")
                .is_some_and(|n| n.id() == id)
                && (java_has_super_child(parent)
                    || java_is_qualified_this(parent)
                    || is_java_package_prefix_in_field_access(node, ancestors, src))
        }
        "labeled_statement" | "break_statement" | "continue_statement" | "scoped_identifier" => {
            true
        }
        "marker_annotation" | "annotation" => parent
            .child_by_field_name("name")
            .is_some_and(|n| n.id() == id),
        "element_value_pair" => parent
            .child_by_field_name("key")
            .is_some_and(|n| n.id() == id),
        _ => false,
    }
}

fn collect_direct_java_type_params<'a>(node: Node<'_>, src: &'a [u8], out: &mut ScopedNames<'a>) {
    visit_direct_java_type_params(node, src, |name| out.push(name));
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/treesitter/java_wildcards.rs"]
mod tests;
