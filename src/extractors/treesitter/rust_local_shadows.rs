use std::collections::HashMap;
use std::sync::Arc;

use tree_sitter::Node;

use crate::errors::ClaimLockError;
use crate::extractors::languages::{MAX_AST_DEPTH, node_text, strip_rust_raw_ident};

use super::ParsedSource;
use super::deps::{DepWalkEvent, ast_depth_error};
#[cfg(test)]
pub(super) use super::rust_items::collect_rust_pattern_names;
pub(super) use super::rust_items::{
    RustContainerScan, RustNs, RustOwnItems, cached_rust_container_scan,
    collect_rust_fn_param_names, collect_rust_pattern_names_in_scope, collect_rust_scope_own_items,
    has_direct_mut_specifier, is_rust_macro_name, is_rust_type_or_path_root, visit_rust_dep_ident,
};
use super::rust_scopes::RustModScopes;

#[derive(Clone, Copy)]
pub(super) struct RustShadowMark {
    pop_layer: bool,
    values_len: usize,
    types_len: usize,
    consts_len: usize,
    macros_len: Option<usize>,
}

#[derive(Debug, Default)]
struct ShadowDepthStack {
    depths: HashMap<String, Vec<usize>>,
    trail: Vec<String>,
}

impl ShadowDepthStack {
    fn push(&mut self, name: &str, depth: usize) {
        let trimmed = strip_rust_raw_ident(name.trim());
        if trimmed.is_empty() || trimmed == "_" {
            return;
        }
        self.depths
            .entry(trimmed.to_owned())
            .or_default()
            .push(depth);
        self.trail.push(trimmed.to_owned());
    }

    const fn len(&self) -> usize {
        self.trail.len()
    }

    const fn is_empty(&self) -> bool {
        self.trail.is_empty()
    }

    fn max_depth(&self, name: &str) -> Option<usize> {
        let norm = strip_rust_raw_ident(name.trim());
        self.depths.get(norm).and_then(|v| v.last().copied())
    }

    fn truncate(&mut self, prev: usize) {
        let start = prev.min(self.trail.len());
        for name in self.trail.drain(start..) {
            if let Some(stack) = self.depths.get_mut(&name) {
                stack.pop();
                if stack.is_empty() {
                    self.depths.remove(&name);
                }
            }
        }
    }
}

#[derive(Debug, Default)]
struct RustShadowLayer {
    values: ShadowDepthStack,
    types: ShadowDepthStack,
    consts: ShadowDepthStack,
}

/// Lexical value/type shadow stack for Rust local bindings (`let`, parameters, closures,
/// `for`/`if let`/`while let`/`match` patterns, const generics, and generic type parameters).
///
/// Separate layers isolate nested items (`mod_item`, or `fn`/`struct`/etc. inside a block),
/// which in Rust cannot capture outer locals or generic parameters.
#[derive(Debug)]
pub(super) struct RustLocalShadows {
    layers: Vec<RustShadowLayer>,
    macros: ShadowDepthStack,
    sym_start: usize,
    base_macros: Vec<(Arc<RustContainerScan>, usize)>,
    base_macro_count: usize,
}

impl Default for RustLocalShadows {
    fn default() -> Self {
        Self {
            layers: vec![RustShadowLayer::default()],
            macros: ShadowDepthStack::default(),
            sym_start: 0,
            base_macros: Vec::new(),
            base_macro_count: 0,
        }
    }
}

impl RustLocalShadows {
    pub(super) fn build_for_outer_prefix(
        parsed: &ParsedSource,
        prefix: Node<'_>,
        sym_parent_id: Option<usize>,
        mod_depth: usize,
        target_label: &str,
    ) -> Result<Option<Self>, ClaimLockError> {
        if prefix.parent().map(|n| n.id()) == sym_parent_id {
            return Ok(None);
        }
        Self::build(parsed, prefix, mod_depth, target_label).map(Some)
    }

    pub(super) fn build(
        parsed: &ParsedSource,
        sym_node: Node<'_>,
        mod_depth: usize,
        target_label: &str,
    ) -> Result<Self, ClaimLockError> {
        let mut shadows = Self {
            sym_start: sym_node.start_byte(),
            ..Self::default()
        };
        let src = parsed.source_bytes();
        let sym_start = shadows.sym_start;
        let mut ancestors = Vec::new();
        let mut cur = sym_node.parent();
        let mut depth = 0usize;
        let mut hit_boundary = false;
        while let Some(node) = cur {
            if depth > MAX_AST_DEPTH {
                return Err(ast_depth_error(target_label));
            }
            if !hit_boundary {
                if matches!(node.kind(), "mod_item" | "source_file" | "block") {
                    hit_boundary = true;
                } else if matches!(node.kind(), "impl_item" | "trait_item") {
                    shadows.push_type_parameters(node, src, mod_depth);
                }
            }
            if matches!(node.kind(), "source_file" | "mod_item" | "block") {
                ancestors.push(node);
            }
            cur = node.parent();
            depth += 1;
        }
        ancestors.reverse();
        let mut scope_depth = 1usize;
        for anc in ancestors {
            let container = match anc.kind() {
                "mod_item" => {
                    scope_depth += 1;
                    anc.child_by_field_name("body")
                }
                "source_file" | "block" => Some(anc),
                _ => None,
            };
            if let Some(body) = container {
                let scan = cached_rust_container_scan(parsed, body);
                if anc.kind() == "block" && scan.has_scope_decls {
                    scope_depth += 1;
                }
                let cnt = scan.macro_ends.partition_point(|&end| end <= sym_start);
                if cnt > 0 {
                    shadows.base_macros.push((scan, scope_depth));
                    shadows.base_macro_count = shadows.base_macro_count.saturating_add(cnt);
                }
            }
        }
        Ok(shadows)
    }

    pub(super) const fn base_macro_count(&self) -> usize {
        self.base_macro_count
    }

    pub(super) fn is_empty(&self) -> bool {
        self.layers.len() <= 1
            && self.macros.is_empty()
            && self.base_macros.is_empty()
            && self
                .layers
                .first()
                .is_none_or(|l| l.values.is_empty() && l.types.is_empty() && l.consts.is_empty())
    }

    fn top(&self) -> &RustShadowLayer {
        &self.layers[self.layers.len() - 1]
    }

    fn top_mut(&mut self) -> &mut RustShadowLayer {
        let idx = self.layers.len() - 1;
        &mut self.layers[idx]
    }

    pub(super) fn is_value_shadowed(&self, name: &str, import_depth: usize) -> bool {
        self.top()
            .values
            .max_depth(name)
            .is_some_and(|sd| sd >= import_depth)
    }

    pub(super) fn is_type_shadowed(&self, name: &str, import_depth: usize) -> bool {
        self.top()
            .types
            .max_depth(name)
            .is_some_and(|sd| sd >= import_depth)
    }

    fn max_macro_depth(&self, name: &str) -> Option<usize> {
        let local = self.macros.max_depth(name);
        let norm = strip_rust_raw_ident(name.trim());
        let base = self.base_macros.iter().rev().find_map(|(scan, d)| {
            scan.macros
                .get(norm)
                .filter(|&&end| end <= self.sym_start)
                .map(|_| *d)
        });
        match (local, base) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        }
    }

    pub(super) fn is_macro_shadowed(&self, name: &str, import_depth: usize) -> bool {
        self.max_macro_depth(name)
            .is_some_and(|sd| sd >= import_depth)
    }

    pub(super) fn has_any_value_shadow(&self, name: &str) -> bool {
        self.top().values.max_depth(name).is_some()
    }

    pub(super) fn has_any_type_shadow(&self, name: &str) -> bool {
        self.top().types.max_depth(name).is_some()
    }

    pub(super) fn has_any_macro_shadow(&self, name: &str) -> bool {
        self.max_macro_depth(name).is_some()
    }

    pub(super) fn is_const_shadowed(&self, name: &str, import_depth: usize) -> bool {
        self.top()
            .consts
            .max_depth(name)
            .is_some_and(|sd| sd >= import_depth)
    }

    pub(super) fn has_any_const_shadow(&self, name: &str) -> bool {
        self.top().consts.max_depth(name).is_some()
    }

    pub(super) fn is_ns_shadowed(
        &self,
        name: &str,
        ns: RustNs,
        allow_const: bool,
        import_depth: usize,
    ) -> bool {
        match ns {
            RustNs::Value => self.is_value_shadowed(name, import_depth),
            RustNs::Type => {
                self.is_type_shadowed(name, import_depth)
                    || (allow_const && self.is_const_shadowed(name, import_depth))
            }
            RustNs::Macro => self.is_macro_shadowed(name, import_depth),
        }
    }

    pub(super) fn has_any_ns_shadow(&self, name: &str, ns: RustNs, allow_const: bool) -> bool {
        match ns {
            RustNs::Value => self.has_any_value_shadow(name),
            RustNs::Type => {
                self.has_any_type_shadow(name) || (allow_const && self.has_any_const_shadow(name))
            }
            RustNs::Macro => self.has_any_macro_shadow(name),
        }
    }

    pub(super) fn save_mark(&self) -> RustShadowMark {
        let top = self.top();
        RustShadowMark {
            pop_layer: false,
            values_len: top.values.len(),
            types_len: top.types.len(),
            consts_len: top.consts.len(),
            macros_len: None,
        }
    }

    pub(super) fn push_values(&mut self, names: &[String], depth: usize) {
        let values = &mut self.top_mut().values;
        for name in names {
            values.push(name, depth);
        }
    }

    pub(super) fn push_macro(&mut self, name: &str, depth: usize) {
        self.macros.push(name, depth);
    }

    pub(super) fn enter(
        &mut self,
        node: Node<'_>,
        parent: Option<Node<'_>>,
        src: &[u8],
        rust_scopes: &RustModScopes<'_>,
    ) -> Option<RustShadowMark> {
        let kind = node.kind();
        let isolate = kind == "mod_item"
            || (is_rust_item_kind(kind)
                && parent
                    .or_else(|| node.parent())
                    .is_some_and(|p| matches!(p.kind(), "block" | "expression_statement")));
        let save_scope = isolate
            || matches!(
                kind,
                "block"
                    | "function_item"
                    | "function_signature_item"
                    | "struct_item"
                    | "enum_item"
                    | "union_item"
                    | "trait_item"
                    | "impl_item"
                    | "type_item"
                    | "associated_type"
                    | "closure_expression"
                    | "for_expression"
                    | "if_expression"
                    | "while_expression"
                    | "match_arm"
            );
        if !save_scope {
            return None;
        }
        let mut mark = self.save_mark();
        if matches!(kind, "block" | "mod_item") {
            mark.macros_len = Some(self.macros.len());
        }
        if isolate {
            self.layers.push(RustShadowLayer::default());
            mark.pop_layer = true;
        }
        let mod_depth = rust_scopes.depth();
        if is_rust_type_param_owner(kind) {
            self.push_type_parameters(node, src, mod_depth);
        }
        Some(mark)
    }

    pub(super) fn pop(&mut self, mark: RustShadowMark) {
        if mark.pop_layer && self.layers.len() > 1 {
            self.layers.pop();
        }
        let top = self.top_mut();
        top.values.truncate(mark.values_len);
        top.types.truncate(mark.types_len);
        top.consts.truncate(mark.consts_len);
        if let Some(m) = mark.macros_len {
            self.macros.truncate(m);
        }
    }

    fn push_type_parameters(&mut self, owner: Node<'_>, src: &[u8], depth: usize) {
        let Some(tp_list) = owner.child_by_field_name("type_parameters") else {
            return;
        };
        let top = self.top_mut();
        let mut cur = tp_list.walk();
        for child in tp_list.named_children(&mut cur) {
            match child.kind() {
                "type_identifier" => top.types.push(node_text(child, src), depth),
                "type_parameter" | "constrained_type_parameter" | "optional_type_parameter" => {
                    if let Some(name) = child
                        .child_by_field_name("name")
                        .or_else(|| child.child_by_field_name("left"))
                        && name.kind() == "type_identifier"
                    {
                        top.types.push(node_text(name, src), depth);
                    }
                }
                "const_parameter" => {
                    if let Some(name) = child.child_by_field_name("name") {
                        let text = node_text(name, src);
                        top.values.push(text, depth);
                        top.consts.push(text, depth);
                    }
                }
                _ => {}
            }
        }
    }
}

fn is_rust_item_kind(kind: &str) -> bool {
    matches!(
        kind,
        "function_item"
            | "function_signature_item"
            | "struct_item"
            | "enum_item"
            | "union_item"
            | "trait_item"
            | "impl_item"
            | "type_item"
            | "const_item"
            | "static_item"
    )
}

fn is_rust_type_param_owner(kind: &str) -> bool {
    kind == "associated_type"
        || (is_rust_item_kind(kind) && !matches!(kind, "const_item" | "static_item"))
}

enum RustDeferredBind {
    None,
    BeforeChild(usize, Vec<String>, usize),
    AfterNode(Vec<String>, usize),
    AfterMacro(String, usize),
}

fn collect_rust_deferred_bind(
    node: Node<'_>,
    src: &[u8],
    rust_scopes: &RustModScopes<'_>,
) -> RustDeferredBind {
    let cur_depth = rust_scopes.depth();
    match node.kind() {
        "function_item" | "closure_expression" => {
            let names = collect_rust_fn_param_names(node, src, rust_scopes);
            if !names.is_empty()
                && let Some(body) = node.child_by_field_name("body")
            {
                return RustDeferredBind::BeforeChild(body.id(), names, cur_depth);
            }
        }
        "for_expression" => {
            if let (Some(pat), Some(body)) = (
                node.child_by_field_name("pattern"),
                node.child_by_field_name("body"),
            ) {
                let mut names = Vec::new();
                collect_rust_pattern_names_in_scope(
                    pat,
                    src,
                    true,
                    false,
                    Some(rust_scopes),
                    &mut names,
                );
                if !names.is_empty() {
                    return RustDeferredBind::BeforeChild(body.id(), names, cur_depth);
                }
            }
        }
        "let_declaration" | "let_condition" => {
            if let Some(pat) = node.child_by_field_name("pattern") {
                let irrefutable = node.kind() == "let_declaration"
                    && node.child_by_field_name("alternative").is_none();
                let forced =
                    irrefutable && pat.kind() == "identifier" && has_direct_mut_specifier(node);
                let mut names = Vec::new();
                collect_rust_pattern_names_in_scope(
                    pat,
                    src,
                    irrefutable,
                    forced,
                    Some(rust_scopes),
                    &mut names,
                );
                if !names.is_empty() {
                    return RustDeferredBind::AfterNode(names, cur_depth);
                }
            }
        }
        "match_pattern" => {
            let mut names = Vec::new();
            collect_rust_pattern_names_in_scope(
                node,
                src,
                false,
                false,
                Some(rust_scopes),
                &mut names,
            );
            if !names.is_empty() {
                return match node.child_by_field_name("condition") {
                    Some(cond) => RustDeferredBind::BeforeChild(cond.id(), names, cur_depth),
                    None => RustDeferredBind::AfterNode(names, cur_depth),
                };
            }
        }
        "macro_definition" => {
            if let Some(name) = node.child_by_field_name("name") {
                let norm = strip_rust_raw_ident(node_text(name, src).trim());
                if !norm.is_empty() {
                    return RustDeferredBind::AfterMacro(norm.to_owned(), cur_depth);
                }
            }
        }
        _ => {}
    }
    RustDeferredBind::None
}

pub(super) fn enter_rust_shadow_scope<'tree>(
    node: Node<'tree>,
    parent: Option<Node<'tree>>,
    src: &[u8],
    rust_scopes: &RustModScopes<'_>,
    rust_shadows: &mut RustLocalShadows,
    stack: &mut Vec<DepWalkEvent<'tree>>,
) -> Option<RustShadowMark> {
    let mark = rust_shadows.enter(node, parent, src, rust_scopes)?;
    if node.kind() == "if_expression" && node.child_by_field_name("alternative").is_some() {
        Some(mark)
    } else {
        stack.push(DepWalkEvent::PopRustShadow(mark));
        None
    }
}

pub(super) fn push_rust_dep_children<'tree>(
    node: Node<'tree>,
    depth: usize,
    src: &[u8],
    rust_scopes: &RustModScopes<'_>,
    deferred_if_pop: Option<RustShadowMark>,
    stack: &mut Vec<DepWalkEvent<'tree>>,
) {
    let mut before_bind = None;
    match collect_rust_deferred_bind(node, src, rust_scopes) {
        RustDeferredBind::None => {}
        RustDeferredBind::BeforeChild(id, names, d) => before_bind = Some((id, names, d)),
        RustDeferredBind::AfterNode(names, d) => {
            stack.push(DepWalkEvent::ApplyRustValueShadow(names, d));
        }
        RustDeferredBind::AfterMacro(name, d) => {
            stack.push(DepWalkEvent::ApplyRustMacroShadow(name, d));
        }
    }
    let alt_id = deferred_if_pop
        .and_then(|_| node.child_by_field_name("alternative"))
        .map(|a| a.id());
    let start = stack.len();
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if alt_id == Some(child.id())
            && let Some(mark) = deferred_if_pop
        {
            stack.push(DepWalkEvent::PopRustShadow(mark));
        }
        if before_bind
            .as_ref()
            .is_some_and(|(id, _, _)| *id == child.id())
            && let Some((_, names, d)) = before_bind.take()
        {
            stack.push(DepWalkEvent::ApplyRustValueShadow(names, d));
        }
        stack.push(DepWalkEvent::Enter(child, depth + 1));
    }
    stack[start..].reverse();
}

fn is_first_captured_binding(parent: Node<'_>, node_id: usize) -> bool {
    let mut cur = parent.walk();
    parent
        .named_children(&mut cur)
        .find(|c| !matches!(c.kind(), "line_comment" | "block_comment"))
        .is_some_and(|first| first.id() == node_id)
}

pub(super) fn is_rust_irrefutable_pattern_leaf_with_ancestors<'tree>(
    node: Node<'tree>,
    ancestors: Option<&[Node<'tree>]>,
) -> bool {
    if node.kind() != "identifier" {
        return false;
    }
    let mut cur = node;
    for step in 0..MAX_AST_DEPTH {
        let Some(parent) = (match ancestors {
            Some(chain) => chain
                .len()
                .checked_sub(step + 1)
                .map(|i| chain[i])
                .or_else(|| cur.parent()),
            None => cur.parent(),
        }) else {
            return false;
        };
        let cur_id = cur.id();
        match parent.kind() {
            "tuple_pattern" | "slice_pattern" | "reference_pattern" | "or_pattern" => {}
            "captured_pattern" if !(step == 0 && is_first_captured_binding(parent, cur_id)) => {}
            "field_pattern"
                if parent
                    .child_by_field_name("pattern")
                    .is_some_and(|p| p.id() == cur_id) => {}
            "struct_pattern" | "tuple_struct_pattern"
                if parent
                    .child_by_field_name("type")
                    .is_none_or(|t| t.id() != cur_id) => {}
            "let_declaration" => {
                return parent.child_by_field_name("alternative").is_none()
                    && parent
                        .child_by_field_name("pattern")
                        .is_some_and(|p| p.id() == cur_id)
                    && !(step == 0 && has_direct_mut_specifier(parent));
            }
            "parameter" | "variadic_parameter" => {
                return parent
                    .child_by_field_name("pattern")
                    .is_some_and(|p| p.id() == cur_id)
                    && !(step == 0 && has_direct_mut_specifier(parent));
            }
            "for_expression" => {
                return parent
                    .child_by_field_name("pattern")
                    .is_some_and(|p| p.id() == cur_id);
            }
            "closure_parameters" => return true,
            _ => return false,
        }
        cur = parent;
    }
    false
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/treesitter/rust_local_shadows.rs"]
mod tests;
