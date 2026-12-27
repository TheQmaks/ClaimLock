use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use tree_sitter::Node;

use crate::extractors::languages::{
    MAX_AST_DEPTH, NodeLocator, extract_rust_scope_imports, node_text, strip_rust_raw_ident,
};

use super::ParsedSource;
use super::callees::collect_rust_scoped_segments;
use super::deps::DepSink;
use super::noise::is_wildcard_builtin_ident;
use super::rust_attrs::{is_rust_attribute_path, is_rust_attribute_path_with_ancestors};
use super::rust_local_shadows::{
    RustLocalShadows, is_rust_irrefutable_pattern_leaf_with_ancestors,
};
use super::rust_scopes::{RustModScopes, RustRootScopeInfo};
use super::rust_use_select::MAX_RUST_RESOLVED_PATH_BYTES;
use crate::errors::ClaimLockError;
use crate::extractors::languages::LanguageId;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum RustNs {
    Value,
    Type,
    Macro,
}

#[derive(Debug, Default, Clone)]
pub(super) struct RustOwnItems {
    pub(super) values: HashSet<String>,
    pub(super) types: HashSet<String>,
    pub(super) consts: HashSet<String>,
    pub(super) unit_structs: HashSet<String>,
}

impl RustOwnItems {
    pub(super) fn contains(&self, name: &str, ns: RustNs) -> bool {
        match ns {
            RustNs::Value => self.values.contains(name),
            RustNs::Type => self.types.contains(name),
            RustNs::Macro => false,
        }
    }

    pub(super) fn contains_ex(&self, name: &str, ns: RustNs, allow_const: bool) -> bool {
        self.contains(name, ns) || (allow_const && self.consts.contains(name))
    }

    pub(super) fn is_unit_struct_or_const(&self, name: &str) -> bool {
        self.unit_structs.contains(name) || self.consts.contains(name)
    }
}

#[derive(Debug, Default)]
pub(super) struct RustContainerScan {
    pub(super) has_scope_decls: bool,
    pub(super) macro_ends: Vec<usize>,
    pub(super) macros: HashMap<String, usize>,
    pub(super) inline_mods: HashMap<String, Option<NodeLocator>>,
    pub(super) child_count: usize,
    pub(super) inline_mod_bytes: usize,
}

pub(super) fn cached_rust_container_scan(
    parsed: &ParsedSource,
    container: Node<'_>,
) -> Arc<RustContainerScan> {
    parsed.get_or_insert_rust_container_scan(container.id(), || {
        let src = parsed.source_bytes();
        let mut scan = RustContainerScan::default();
        let mut cur = container.walk();
        for child in container.children(&mut cur) {
            scan.child_count = scan.child_count.saturating_add(1);
            match child.kind() {
                "use_declaration"
                | "extern_crate_declaration"
                | "function_item"
                | "struct_item"
                | "enum_item"
                | "union_item"
                | "type_item"
                | "const_item"
                | "static_item"
                | "trait_item"
                | "foreign_mod_item" => scan.has_scope_decls = true,
                "mod_item" => {
                    scan.has_scope_decls = true;
                    if let Some(name_node) = child.child_by_field_name("name") {
                        let norm = strip_rust_raw_ident(node_text(name_node, src).trim());
                        if !norm.is_empty() {
                            let body_loc = child
                                .child_by_field_name("body")
                                .map(NodeLocator::from_node);
                            scan.inline_mods
                                .entry(norm.to_owned())
                                .and_modify(|slot| *slot = None)
                                .or_insert_with(|| {
                                    scan.inline_mod_bytes = scan
                                        .inline_mod_bytes
                                        .saturating_add(norm.len())
                                        .saturating_add(size_of::<NodeLocator>());
                                    body_loc
                                });
                        }
                    }
                }
                "macro_definition" => {
                    if let Some(name) = child.child_by_field_name("name") {
                        let norm = strip_rust_raw_ident(node_text(name, src).trim());
                        if !norm.is_empty() && !scan.macros.contains_key(norm) {
                            let end = child.end_byte();
                            scan.macros.insert(norm.to_owned(), end);
                            scan.macro_ends.push(end);
                        }
                    }
                }
                _ => {}
            }
        }
        scan
    })
}

fn resolve_external_rust_root_globs(
    all: &BTreeSet<String>,
    info: &RustRootScopeInfo,
) -> (Vec<String>, bool) {
    let scopes = RustModScopes::new(&info.use_map, info);
    let mut globs = BTreeSet::new();
    for imp in all {
        let Some(raw_prefix) = imp.strip_suffix("::*") else {
            continue;
        };
        if raw_prefix.is_empty() || raw_prefix.starts_with("::") {
            globs.insert(imp.clone());
            continue;
        }
        let segs: Vec<&str> = raw_prefix.split("::").collect();
        let resolved = scopes.resolve_scoped_all(&segs, RustNs::Type);
        if scopes.has_limit_error() {
            return (Vec::new(), true);
        }
        if resolved.is_empty() {
            if !matches!(raw_prefix, "crate" | "::crate" | "self") {
                globs.insert(imp.clone());
            }
            continue;
        }
        for target in resolved {
            if matches!(target.as_str(), "crate" | "::crate" | "self") {
                continue;
            }
            if target.len().saturating_add(3) > MAX_RUST_RESOLVED_PATH_BYTES {
                return (Vec::new(), true);
            }
            globs.insert(format!("{target}::*"));
        }
    }
    (globs.into_iter().collect(), scopes.has_limit_error())
}

pub(super) fn collect_rust_root_scope_info(
    root: Node<'_>,
    src: &[u8],
) -> (RustRootScopeInfo, bool) {
    let scope = extract_rust_scope_imports(root, src);
    let own_items = collect_rust_scope_own_items(root, src);
    let mut info = RustRootScopeInfo {
        use_map: scope.map,
        extra_uses: scope.extra_uses,
        externs: scope.externs,
        globs: Vec::new(),
        own_items,
    };
    let (globs, glob_exhausted) = resolve_external_rust_root_globs(&scope.all, &info);
    info.globs = globs;
    (info, scope.exhausted || glob_exhausted)
}

pub(super) fn collect_rust_scope_own_items(scope_node: Node<'_>, src: &[u8]) -> RustOwnItems {
    let mut items = RustOwnItems::default();
    let mut cur = scope_node.walk();
    for child in scope_node.children(&mut cur) {
        match child.kind() {
            "const_item" => {
                insert_rust_item_name(child, src, &mut items.values);
                insert_rust_item_name(child, src, &mut items.consts);
            }
            "function_item" | "static_item" => {
                insert_rust_item_name(child, src, &mut items.values);
            }
            "enum_item" | "union_item" | "type_item" | "trait_item" | "mod_item" => {
                insert_rust_item_name(child, src, &mut items.types);
            }
            "struct_item" => {
                if let Some(name) = child.child_by_field_name("name") {
                    let norm = strip_rust_raw_ident(node_text(name, src).trim());
                    if !norm.is_empty() {
                        items.types.insert(norm.to_owned());
                        let mut scur = child.walk();
                        let (mut braced, mut tuple) = (false, false);
                        for c in child.named_children(&mut scur) {
                            match c.kind() {
                                "field_declaration_list" => braced = true,
                                "ordered_field_declaration_list" => tuple = true,
                                _ => {}
                            }
                        }
                        if !braced {
                            items.values.insert(norm.to_owned());
                            if !tuple {
                                items.unit_structs.insert(norm.to_owned());
                            }
                        }
                    }
                }
            }
            "foreign_mod_item" => {
                if let Some(body) = child.child_by_field_name("body") {
                    let mut bcur = body.walk();
                    for sub in body.children(&mut bcur) {
                        match sub.kind() {
                            "function_signature_item" | "static_item" => {
                                insert_rust_item_name(sub, src, &mut items.values);
                            }
                            "type_item" => insert_rust_item_name(sub, src, &mut items.types),
                            _ => {}
                        }
                    }
                }
            }
            _ => {}
        }
    }
    items
}

fn insert_rust_item_name(item: Node<'_>, src: &[u8], out: &mut HashSet<String>) {
    if let Some(name) = item.child_by_field_name("name") {
        let norm = strip_rust_raw_ident(node_text(name, src).trim());
        if !norm.is_empty() {
            out.insert(norm.to_owned());
        }
    }
}

pub(super) fn has_direct_mut_specifier(owner: Node<'_>) -> bool {
    let mut cur = owner.walk();
    owner
        .children(&mut cur)
        .any(|c| c.kind() == "mutable_specifier")
}

fn anc_pair<'tree>(
    node: Node<'tree>,
    ancestors: Option<&[Node<'tree>]>,
) -> (Option<Node<'tree>>, Option<Node<'tree>>) {
    if let Some(chain) = ancestors {
        (
            chain.last().copied(),
            chain.len().checked_sub(2).map(|i| chain[i]),
        )
    } else {
        let p = node.parent();
        (p, p.and_then(|n| n.parent()))
    }
}

fn is_resolvable_rust_unit_or_const(norm: &str, rust_scopes: &RustModScopes<'_>) -> bool {
    rust_scopes
        .resolve_ident_all_filtered(norm, RustNs::Value, false, None)
        .is_some_and(|v| !v.is_empty())
        || rust_scopes.has_local_unit_struct_or_const(norm)
}

pub(super) fn collect_rust_fn_param_names(
    fn_node: Node<'_>,
    src: &[u8],
    rust_scopes: &RustModScopes<'_>,
) -> Vec<String> {
    let mut out = Vec::new();
    let Some(params) = fn_node.child_by_field_name("parameters") else {
        return out;
    };
    let mut cur = params.walk();
    for param in params.named_children(&mut cur) {
        match param.kind() {
            "parameter" => {
                if let Some(pat) = param.child_by_field_name("pattern") {
                    let forced = pat.kind() == "identifier" && has_direct_mut_specifier(param);
                    collect_rust_pattern_names_in_scope(
                        pat,
                        src,
                        true,
                        forced,
                        Some(rust_scopes),
                        &mut out,
                    );
                }
            }
            "self_parameter" => out.push("self".to_owned()),
            _ if fn_node.kind() == "closure_expression" => {
                collect_rust_pattern_names_in_scope(
                    param,
                    src,
                    true,
                    false,
                    Some(rust_scopes),
                    &mut out,
                );
            }
            _ => {}
        }
    }
    out
}

#[cfg(test)]
pub(super) fn collect_rust_pattern_names(
    root: Node<'_>,
    src: &[u8],
    irrefutable: bool,
    out: &mut Vec<String>,
) {
    collect_rust_pattern_names_in_scope(root, src, irrefutable, false, None, out);
}

pub(super) fn collect_rust_pattern_names_in_scope(
    root: Node<'_>,
    src: &[u8],
    irrefutable: bool,
    initial_forced: bool,
    rust_scopes: Option<&RustModScopes<'_>>,
    out: &mut Vec<String>,
) {
    let mut stack = vec![(root, 0usize, initial_forced)];
    while let Some((node, d, forced)) = stack.pop() {
        if d >= MAX_AST_DEPTH {
            continue;
        }
        match node.kind() {
            "identifier" => {
                let text = strip_rust_raw_ident(node_text(node, src).trim());
                let is_lowercase = text
                    .trim_start_matches('_')
                    .chars()
                    .next()
                    .is_some_and(char::is_lowercase);
                let is_unit_or_const = irrefutable
                    && !forced
                    && !is_lowercase
                    && rust_scopes.is_some_and(|rs| is_resolvable_rust_unit_or_const(text, rs));
                let is_binding = !text.is_empty()
                    && text != "_"
                    && ((irrefutable && !is_unit_or_const) || forced || is_lowercase);
                if is_binding {
                    out.push(text.to_owned());
                }
            }
            "shorthand_field_identifier" => {
                let text = strip_rust_raw_ident(node_text(node, src).trim());
                if !text.is_empty() && text != "_" {
                    out.push(text.to_owned());
                }
            }
            "mut_pattern" | "ref_pattern" => {
                let mut cur = node.walk();
                for c in node.named_children(&mut cur) {
                    stack.push((c, d + 1, true));
                }
            }
            "captured_pattern" => {
                let mut cur = node.walk();
                let mut first = true;
                for c in node.named_children(&mut cur) {
                    if !matches!(c.kind(), "line_comment" | "block_comment") {
                        stack.push((c, d + 1, first || forced));
                        first = false;
                    }
                }
            }
            "field_pattern" => push_rust_field_pattern(node, d + 1, forced, &mut stack),
            "struct_pattern" | "tuple_struct_pattern" => {
                push_named_except(
                    node,
                    node.child_by_field_name("type"),
                    d + 1,
                    forced,
                    &mut stack,
                );
            }
            "match_pattern" => {
                push_named_except(
                    node,
                    node.child_by_field_name("condition"),
                    d + 1,
                    forced,
                    &mut stack,
                );
            }
            "tuple_pattern" | "slice_pattern" | "reference_pattern" | "or_pattern" => {
                push_named_except(node, None, d + 1, forced, &mut stack);
            }
            _ => {}
        }
    }
}

fn push_rust_field_pattern<'tree>(
    node: Node<'tree>,
    next_d: usize,
    forced: bool,
    stack: &mut Vec<(Node<'tree>, usize, bool)>,
) {
    if let Some(pat) = node.child_by_field_name("pattern") {
        stack.push((pat, next_d, forced));
        return;
    }
    let mut cur = node.walk();
    for c in node.named_children(&mut cur) {
        if matches!(
            c.kind(),
            "shorthand_field_identifier" | "identifier" | "mut_pattern" | "ref_pattern"
        ) {
            stack.push((c, next_d, true));
        }
    }
}

fn push_named_except<'tree>(
    node: Node<'tree>,
    skip: Option<Node<'tree>>,
    next_d: usize,
    forced: bool,
    stack: &mut Vec<(Node<'tree>, usize, bool)>,
) {
    let skip_id = skip.map(|s| s.id());
    let mut cur = node.walk();
    for c in node.named_children(&mut cur) {
        if Some(c.id()) != skip_id {
            stack.push((c, next_d, forced));
        }
    }
}

pub(super) fn is_rust_macro_name(node: Node<'_>) -> bool {
    is_rust_attribute_path(node)
        || node.parent().is_some_and(|p| {
            p.kind() == "macro_invocation"
                && p.child_by_field_name("macro")
                    .is_some_and(|m| m.id() == node.id())
        })
}

fn is_rust_macro_name_with_ancestors(
    node: Node<'_>,
    parent: Option<Node<'_>>,
    grandparent: Option<Node<'_>>,
) -> bool {
    is_rust_attribute_path_with_ancestors(node, parent, grandparent)
        || parent.is_some_and(|p| {
            p.kind() == "macro_invocation"
                && p.child_by_field_name("macro")
                    .is_some_and(|m| m.id() == node.id())
        })
}

fn is_bare_rust_type_arg_with_parent(node: Node<'_>, parent: Option<Node<'_>>) -> bool {
    node.kind() == "type_identifier" && parent.is_some_and(|p| p.kind() == "type_arguments")
}

fn is_rust_turbofish_type_child_with_parent(node: Node<'_>, parent: Option<Node<'_>>) -> bool {
    parent.is_some_and(|p| {
        matches!(p.kind(), "generic_type" | "generic_type_with_turbofish")
            && p.child_by_field_name("type")
                .is_some_and(|ty| ty.id() == node.id())
    })
}

pub(super) fn is_rust_type_or_path_root(node: Node<'_>) -> bool {
    is_rust_type_or_path_root_with_parent(node, node.parent())
}

fn is_rust_type_or_path_root_with_parent(node: Node<'_>, parent: Option<Node<'_>>) -> bool {
    node.kind() == "type_identifier"
        || is_rust_turbofish_type_child_with_parent(node, parent)
        || parent.is_some_and(|p| {
            matches!(p.kind(), "scoped_identifier" | "scoped_type_identifier")
                && p.child_by_field_name("path")
                    .is_some_and(|path| path.id() == node.id())
        })
}

/// Resolves a Rust scoped path starting with `super`/`crate`/`self` or an alias bound to a
/// relative module root (`use super as parent`, `use super::super as gp`, `extern crate self as c`)
/// into all canonical `import:<path>` dependencies when it targets imported items.
pub(super) fn emit_rust_relative_scoped_refs(
    node: Node<'_>,
    ancestors: Option<&[Node<'_>]>,
    src: &[u8],
    scopes: &RustModScopes<'_>,
    rust_shadows: Option<&RustLocalShadows>,
    sink: &mut DepSink<'_>,
) -> Result<(), ClaimLockError> {
    if !matches!(node.kind(), "scoped_identifier" | "scoped_type_identifier") {
        return Ok(());
    }
    let (parent, gp) = anc_pair(node, ancestors);
    let is_turbofish_type = is_rust_turbofish_type_child_with_parent(node, parent);
    // Only resolve the outermost scoped path to avoid duplicate work on intermediate prefixes
    // (including `super::Foo` inside `super::Foo::<i32>::new(1)`).
    let (path_owner, owner_parent) = if is_turbofish_type {
        (parent, gp)
    } else {
        (Some(node), parent)
    };
    if owner_parent.is_some_and(|p| {
        let owner_id = path_owner.map(|n| n.id());
        matches!(p.kind(), "scoped_identifier" | "scoped_type_identifier")
            && p.child_by_field_name("path")
                .is_some_and(|path| Some(path.id()) == owner_id)
    }) {
        return Ok(());
    }
    let Some((segments, has_leading_colons)) = collect_rust_scoped_segments(node, src) else {
        return Ok(());
    };
    if has_leading_colons || segments.len() < 2 {
        return Ok(());
    }
    let ns = if node.kind() == "scoped_type_identifier" || is_turbofish_type {
        RustNs::Type
    } else if is_rust_macro_name_with_ancestors(node, parent, gp) {
        RustNs::Macro
    } else {
        RustNs::Value
    };
    let Some(&first) = segments.first() else {
        return Ok(());
    };
    if matches!(first, "super" | "crate" | "self") {
        for resolved in scopes.resolve_scoped_all(&segments, ns) {
            sink.insert(format!("import:{resolved}"))?;
        }
        return Ok(());
    }
    if let Some((_, imp_depth)) = scopes.resolve_relative_frame_alias(first) {
        if rust_shadows.is_some_and(|s| s.is_type_shadowed(first, imp_depth)) {
            return Ok(());
        }
        for resolved in scopes.resolve_scoped_imported_targets(&segments, ns) {
            sink.insert(format!("import:{resolved}"))?;
        }
    }
    Ok(())
}

/// Resolves a bare Rust reference identifier (value, type, bare const-or-type generic arg, or
/// macro/attribute path) against active module scopes and lexical shadows, emitting `import:` or
/// returning `Ok(true)` when it is an unresolved wildcard-retaining reference.
pub(super) fn visit_rust_dep_ident(
    node: Node<'_>,
    ancestors: Option<&[Node<'_>]>,
    src: &[u8],
    scopes: &RustModScopes<'_>,
    rust_shadows: Option<&RustLocalShadows>,
    check_wildcards: bool,
    sink: &mut DepSink<'_>,
) -> Result<bool, ClaimLockError> {
    let norm = strip_rust_raw_ident(node_text(node, src).trim());
    if norm.is_empty() || norm == "_" {
        return Ok(false);
    }
    let (parent, gp) = anc_pair(node, ancestors);
    let allow_const = is_bare_rust_type_arg_with_parent(node, parent);
    let ns = if is_rust_macro_name_with_ancestors(node, parent, gp) {
        RustNs::Macro
    } else if is_rust_type_or_path_root_with_parent(node, parent) {
        RustNs::Type
    } else {
        RustNs::Value
    };
    // In Rust, Type namespace strictly takes precedence over Value/Const in generic arguments
    // (`Vec<T>` resolves imported Type `T` even when `const T` or `<const T: usize>` is in scope).
    if let Some(canons) = scopes.resolve_ident_all_filtered(norm, ns, false, rust_shadows) {
        for canon in canons {
            sink.insert(format!("import:{canon}"))?;
        }
        return Ok(false);
    }
    // Unresolved uppercase irrefutable pattern leaf (`let FOO = 1;`, `let (FOO, x) = p;`) must not
    // spuriously retain external globs when no explicit Value import exists for `FOO`.
    if is_rust_irrefutable_pattern_leaf_with_ancestors(node, ancestors) {
        return Ok(false);
    }
    if allow_const
        && !rust_shadows.is_some_and(|s| s.has_any_ns_shadow(norm, ns, false))
        && !scopes.has_local_item_ex(norm, ns, false)
        && let Some(canons) = scopes.resolve_ident_all_filtered(norm, ns, true, rust_shadows)
    {
        for canon in canons {
            sink.insert(format!("import:{canon}"))?;
        }
        return Ok(false);
    }
    let unresolved = check_wildcards
        && !rust_shadows.is_some_and(|s| s.has_any_ns_shadow(norm, ns, allow_const))
        && !scopes.has_local_item_ex(norm, ns, allow_const)
        && !is_wildcard_builtin_ident(LanguageId::Rust, norm);
    Ok(unresolved)
}

pub(super) fn join_resolved_tail(canon: &str, tail: &[&str]) -> String {
    if tail.is_empty() {
        return canon.to_owned();
    }
    let mut out = String::with_capacity(
        canon.len()
            + tail
                .iter()
                .map(|s| s.len().saturating_add(2))
                .sum::<usize>(),
    );
    out.push_str(canon);
    for seg in tail {
        out.push_str("::");
        out.push_str(seg);
    }
    out
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/treesitter/rust_items.rs"]
mod tests;

pub(super) fn inline_mod_name(body: Node<'_>, src: &[u8]) -> Option<String> {
    let mod_item = body.parent().filter(|p| p.kind() == "mod_item")?;
    let gp = mod_item.parent()?;
    if !matches!(gp.kind(), "source_file" | "declaration_list") {
        return None;
    }
    let norm = strip_rust_raw_ident(node_text(mod_item.child_by_field_name("name")?, src).trim());
    (!norm.is_empty()).then(|| norm.to_owned())
}
