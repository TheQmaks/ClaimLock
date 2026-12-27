use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::Arc;

use tree_sitter::Node;

use crate::errors::ClaimLockError;
use crate::extractors::languages::{MAX_AST_DEPTH, is_java_type_trivia, node_text};

use super::ParsedSource;
use super::deps::ast_depth_error;
use super::deps_budget::pop_parent;

#[derive(Debug, Default)]
pub(super) struct JavaTypeMembers {
    pub(super) types: HashSet<String>,
    pub(super) methods: HashSet<String>,
    pub(super) fields: HashSet<String>,
}

pub(super) type SharedNameSet = Arc<HashSet<String>>;

pub(super) fn is_java_type_decl(kind: &str) -> bool {
    matches!(
        kind,
        "class_declaration"
            | "interface_declaration"
            | "enum_declaration"
            | "record_declaration"
            | "annotation_type_declaration"
    )
}

pub(super) fn collect_java_type_body_members(
    body: Node<'_>,
    src: &[u8],
    members: &mut JavaTypeMembers,
) {
    let insert_name = |node: Node<'_>, set: &mut HashSet<String>| {
        if let Some(n) = node.child_by_field_name("name") {
            set.insert(node_text(n, src).trim().to_owned());
        }
    };
    let mut stack = vec![body];
    while let Some(container) = stack.pop() {
        let mut cur = container.walk();
        for child in container.children(&mut cur) {
            match child.kind() {
                "enum_body_declarations" => stack.push(child),
                k if is_java_type_decl(k) => insert_name(child, &mut members.types),
                "method_declaration" | "annotation_type_element_declaration" => {
                    insert_name(child, &mut members.methods);
                }
                "enum_constant" => insert_name(child, &mut members.fields),
                // tree-sitter-java parses top-level fields in compact source files (JEP 512)
                // as `local_variable_declaration` directly under `program`.
                "field_declaration" | "constant_declaration" | "local_variable_declaration"
                    if child.kind() != "local_variable_declaration"
                        || container.kind() == "program" =>
                {
                    let mut fcur = child.walk();
                    for sub in child.children(&mut fcur) {
                        if sub.kind() == "variable_declarator" {
                            insert_name(sub, &mut members.fields);
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

pub(super) fn cached_java_type_members(
    parsed: &ParsedSource,
    type_node: Node<'_>,
) -> Arc<JavaTypeMembers> {
    let src = parsed.source_bytes();
    parsed.get_or_insert_java_type_members(type_node.id(), || {
        let mut members = JavaTypeMembers::default();
        if let Some(n) = type_node.child_by_field_name("name") {
            members.types.insert(node_text(n, src).trim().to_owned());
        }
        if type_node.kind() == "enum_declaration" {
            members.methods.insert("values".to_owned());
            members.methods.insert("valueOf".to_owned());
        }
        if let Some(body) = type_node.child_by_field_name("body") {
            collect_java_type_body_members(body, src, &mut members);
        }
        members
    })
}

pub(super) fn is_java_type_body(kind: &str) -> bool {
    matches!(
        kind,
        "class_body" | "interface_body" | "enum_body" | "annotation_type_body"
    )
}

pub(super) fn cached_java_body_members(
    parsed: &ParsedSource,
    body_node: Node<'_>,
    known_parent: Option<Node<'_>>,
) -> Option<Arc<JavaTypeMembers>> {
    if body_node.kind() == "program" {
        let src = parsed.source_bytes();
        return Some(parsed.get_or_insert_java_type_members(body_node.id(), || {
            let mut members = JavaTypeMembers::default();
            collect_java_type_body_members(body_node, src, &mut members);
            members
        }));
    }
    let parent = known_parent.or_else(|| body_node.parent())?;
    if is_java_type_decl(parent.kind()) {
        return Some(cached_java_type_members(parsed, parent));
    }
    if matches!(
        parent.kind(),
        "object_creation_expression" | "enum_constant"
    ) {
        let src = parsed.source_bytes();
        return Some(parsed.get_or_insert_java_type_members(body_node.id(), || {
            let mut members = JavaTypeMembers::default();
            collect_java_type_body_members(body_node, src, &mut members);
            members
        }));
    }
    None
}

pub(super) fn collect_enclosing_java_members(
    parsed: &ParsedSource,
    sym_node: Node<'_>,
    target_label: &str,
) -> Result<Vec<Arc<JavaTypeMembers>>, ClaimLockError> {
    let mut sets = Vec::new();
    let (mut cur, mut depth) = (sym_node.parent(), 0usize);
    while let Some(node) = cur {
        if depth > MAX_AST_DEPTH {
            return Err(ast_depth_error(target_label));
        }
        let next_parent = node.parent();
        if (is_java_type_body(node.kind()) || node.kind() == "program")
            && let Some(members) = cached_java_body_members(parsed, node, next_parent)
        {
            sets.push(members);
        }
        cur = next_parent;
        depth += 1;
    }
    Ok(sets)
}

pub(super) fn cached_java_record_components(
    parsed: &ParsedSource,
    record_node: Node<'_>,
) -> Option<SharedNameSet> {
    let src = parsed.source_bytes();
    parsed.get_or_insert_java_record_components(record_node.id(), || {
        let params = record_node.child_by_field_name("parameters")?;
        let mut names = HashSet::new();
        let mut pcur = params.walk();
        for param in params.children(&mut pcur) {
            let name_node = if let Some(n) = param.child_by_field_name("name") {
                Some(n)
            } else if param.kind() == "spread_parameter" {
                let mut scur = param.walk();
                param
                    .children(&mut scur)
                    .find(|c| c.kind() == "variable_declarator")
                    .and_then(|vd| vd.child_by_field_name("name"))
            } else {
                None
            };
            if let Some(n) = name_node {
                let name = node_text(n, src).trim();
                if !name.is_empty() {
                    names.insert(name.to_owned());
                }
            }
        }
        (!names.is_empty()).then_some(names)
    })
}

pub(super) fn collect_enclosing_java_record_components(
    parsed: &ParsedSource,
    root: Node<'_>,
    target_label: &str,
) -> Result<Vec<SharedNameSet>, ClaimLockError> {
    let mut sets = Vec::new();
    let mut anc_opt = root.parent();
    let mut anc_depth = 0usize;
    while let Some(anc) = anc_opt {
        if anc_depth > MAX_AST_DEPTH {
            return Err(ast_depth_error(target_label));
        }
        if anc.kind() == "class_body"
            && let Some(parent) = anc.parent()
            && parent.kind() == "record_declaration"
            && let Some(set) = cached_java_record_components(parsed, parent)
        {
            sets.push(set);
        }
        anc_opt = anc.parent();
        anc_depth += 1;
    }
    Ok(sets)
}

pub(super) fn is_java_type_param_owner(kind: &str) -> bool {
    matches!(
        kind,
        "class_declaration"
            | "interface_declaration"
            | "record_declaration"
            | "method_declaration"
            | "constructor_declaration"
    )
}

pub(super) fn visit_direct_java_type_params<'a>(
    node: Node<'_>,
    src: &'a [u8],
    mut emit: impl FnMut(&'a str),
) {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() != "type_parameters" {
            continue;
        }
        let mut tcur = child.walk();
        for tp in child.children(&mut tcur) {
            if tp.kind() != "type_parameter" {
                continue;
            }
            let mut pcur = tp.walk();
            for sub in tp.children(&mut pcur) {
                if sub.kind() == "type_identifier" {
                    let name = node_text(sub, src).trim();
                    if !name.is_empty() {
                        emit(name);
                    }
                    break;
                }
            }
        }
    }
}

pub(super) fn cached_direct_java_type_params(
    parsed: &ParsedSource,
    owner: Node<'_>,
) -> Option<Arc<HashSet<String>>> {
    let src = parsed.source_bytes();
    parsed.get_or_insert_java_type_params(owner.id(), || {
        let mut names = HashSet::new();
        visit_direct_java_type_params(owner, src, |name| {
            names.insert(name.to_owned());
        });
        (!names.is_empty()).then_some(names)
    })
}

pub(super) fn collect_enclosing_java_type_params(
    parsed: &ParsedSource,
    sym_node: Node<'_>,
    target_label: &str,
) -> Result<Vec<Arc<HashSet<String>>>, ClaimLockError> {
    let mut sets = Vec::new();
    let mut cur = Some(sym_node);
    let mut depth = 0usize;
    while let Some(node) = cur {
        if depth > MAX_AST_DEPTH {
            return Err(ast_depth_error(target_label));
        }
        if is_java_type_param_owner(node.kind())
            && let Some(set) = cached_direct_java_type_params(parsed, node)
        {
            sets.push(set);
        }
        cur = node.parent();
        depth += 1;
    }
    Ok(sets)
}

pub(super) fn collect_java_top_level_types(root: Node<'_>, src: &[u8]) -> HashSet<String> {
    let mut names = HashSet::new();
    let mut cur = root.walk();
    for child in root.children(&mut cur) {
        if is_java_type_decl(child.kind())
            && let Some(n) = child.child_by_field_name("name")
        {
            let name = node_text(n, src).trim();
            if !name.is_empty() {
                names.insert(name.to_owned());
            }
        }
    }
    names
}

pub(super) fn extract_java_package(root: Node<'_>, src: &[u8]) -> (Option<String>, bool) {
    let mut cursor = root.walk();
    for child in root.children(&mut cursor) {
        if child.kind() != "package_declaration" {
            continue;
        }
        let mut pcur = child.walk();
        let Some(path_node) = child
            .named_children(&mut pcur)
            .find(|c| matches!(c.kind(), "scoped_identifier" | "identifier"))
        else {
            return (None, false);
        };
        let mut segs: Vec<&str> = Vec::new();
        let mut stack = vec![(path_node, 0usize)];
        while let Some((node, d)) = stack.pop() {
            if d >= MAX_AST_DEPTH {
                return (None, true);
            }
            match node.kind() {
                "scoped_identifier" => {
                    let mut children = Vec::new();
                    let mut cur = node.walk();
                    for sub in node.named_children(&mut cur) {
                        if !matches!(sub.kind(), "line_comment" | "block_comment") {
                            children.push(sub);
                        }
                    }
                    for sub in children.into_iter().rev() {
                        stack.push((sub, d + 1));
                    }
                }
                "identifier" => {
                    let text = node_text(node, src).trim();
                    if !text.is_empty() {
                        segs.push(text);
                    }
                }
                _ => return (None, false),
            }
        }
        return ((!segs.is_empty()).then(|| segs.join(".")), false);
    }
    (None, false)
}

pub(super) fn split_java_method_reference(node: Node<'_>) -> Option<(Node<'_>, Node<'_>)> {
    let mut lhs = None;
    let mut rhs = None;
    let mut seen_colons = false;
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if matches!(child.kind(), "line_comment" | "block_comment") {
            continue;
        }
        if child.kind() == "::" {
            seen_colons = true;
            continue;
        }
        if !seen_colons {
            if child.is_named() || matches!(child.kind(), "this" | "super") {
                lhs = Some(child);
            }
        } else if child.kind() != "type_arguments" && (child.is_named() || child.kind() == "new") {
            rhs = Some(child);
        }
    }
    Some((lhs?, rhs?))
}

pub(super) fn java_qualified_new_receiver(node: Node<'_>) -> Option<Node<'_>> {
    if node.kind() != "object_creation_expression" {
        return None;
    }
    let mut cur = node.walk();
    for child in node.children(&mut cur) {
        if child.kind() == "new" {
            return None;
        }
        if child.is_named()
            && !matches!(
                child.kind(),
                "line_comment" | "block_comment" | "annotation" | "marker_annotation"
            )
        {
            return Some(child);
        }
    }
    None
}

pub(super) fn java_has_super_child(node: Node<'_>) -> bool {
    if !matches!(node.kind(), "method_invocation" | "field_access") {
        return false;
    }
    let obj_id = node.child_by_field_name("object").map(|o| o.id());
    let mut cur = node.walk();
    node.children(&mut cur)
        .any(|c| c.kind() == "super" && obj_id != Some(c.id()))
}

pub(super) fn java_is_qualified_this(node: Node<'_>) -> bool {
    node.kind() == "field_access"
        && node
            .child_by_field_name("field")
            .is_some_and(|f| f.kind() == "this")
}

pub(super) fn is_java_module_type_ident<'a>(
    mut node: Node<'a>,
    mut ancestors: Option<&[Node<'a>]>,
) -> bool {
    for _ in 0..MAX_AST_DEPTH {
        let (Some(parent), rest) = pop_parent(node, ancestors) else {
            return false;
        };
        let id = node.id();
        match parent.kind() {
            "uses_module_directive" | "provides_module_directive" => return true,
            "scoped_identifier" => {
                if parent
                    .child_by_field_name("scope")
                    .is_none_or(|s| s.id() != id)
                {
                    return false;
                }
                node = parent;
                ancestors = rest;
            }
            _ => return false,
        }
    }
    false
}

pub(super) fn is_java_type_only_ident<'a>(
    mut node: Node<'a>,
    mut ancestors: Option<&[Node<'a>]>,
    src: &[u8],
) -> bool {
    for _ in 0..MAX_AST_DEPTH {
        let (Some(parent), rest) = pop_parent(node, ancestors) else {
            return false;
        };
        let id = node.id();
        match parent.kind() {
            "marker_annotation" | "annotation" => {
                return parent
                    .child_by_field_name("name")
                    .is_some_and(|n| n.id() == id);
            }
            "record_pattern" | "uses_module_directive" | "provides_module_directive" => {
                return true;
            }
            "method_invocation" => {
                return java_has_super_child(parent)
                    && parent
                        .child_by_field_name("object")
                        .is_some_and(|o| o.id() == id);
            }
            "field_access" => {
                let is_obj = parent
                    .child_by_field_name("object")
                    .is_some_and(|o| o.id() == id);
                if !is_obj {
                    return false;
                }
                if java_has_super_child(parent) || java_is_qualified_this(parent) {
                    return true;
                }
                node = parent;
                ancestors = rest;
            }
            "method_reference" => {
                return split_java_method_reference(parent).is_some_and(|(lhs, rhs)| {
                    lhs.id() == id && node_text(rhs, src).trim() == "new"
                });
            }
            "scoped_identifier" => {
                if parent
                    .child_by_field_name("scope")
                    .is_none_or(|s| s.id() != id)
                {
                    return false;
                }
                node = parent;
                ancestors = rest;
            }
            _ => return false,
        }
    }
    false
}

pub(super) struct PartitionedJavaImports {
    pub(super) types: BTreeMap<String, String>,
    pub(super) statics: BTreeMap<String, Vec<String>>,
    pub(super) wildcards: Vec<(String, bool)>,
}

pub(super) fn partition_java_imports(
    all: &BTreeSet<String>,
    map: &mut BTreeMap<String, String>,
) -> PartitionedJavaImports {
    let mut types = BTreeMap::new();
    let mut statics: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut wildcards = Vec::new();
    for imp in all {
        if imp.ends_with(".*") {
            wildcards.push((imp.clone(), imp.starts_with("static ")));
        } else if let Some(fqn) = imp.strip_prefix("static ") {
            if let Some(simple) = fqn.rsplit('.').next() {
                statics
                    .entry(simple.to_owned())
                    .or_default()
                    .push(imp.clone());
            }
        } else if let Some(simple) = imp.rsplit('.').next() {
            types.insert(simple.to_owned(), imp.clone());
        }
    }
    // Single-type imports take precedence over same-named static imports (JLS §7.5.1).
    for (simple, fqn) in &types {
        map.insert(simple.clone(), fqn.clone());
    }
    // Ambiguous same-name static imports must not pick an arbitrary winner from `map`.
    for (simple, list) in &statics {
        if list.len() > 1 && !types.contains_key(simple) {
            map.remove(simple);
        }
    }
    PartitionedJavaImports {
        types,
        statics,
        wildcards,
    }
}

pub(super) fn is_chained_java_field_access(node: Node<'_>, parent: Option<Node<'_>>) -> bool {
    let Some(parent) = parent else {
        return false;
    };
    matches!(parent.kind(), "field_access" | "method_invocation")
        && parent
            .child_by_field_name("object")
            .is_some_and(|obj| obj.id() == node.id())
}

pub(super) fn dot_chain_root_ident<'a>(mut node: Node<'_>, src: &'a [u8]) -> Option<&'a str> {
    let mut depth = 0usize;
    loop {
        if depth >= MAX_AST_DEPTH {
            return None;
        }
        depth += 1;
        match node.kind() {
            "identifier" | "type_identifier" | "this" | "super" => {
                let text = node_text(node, src).trim();
                return (!text.is_empty()).then_some(text);
            }
            "generic_type" | "scoped_type_identifier" | "annotated_type" => {
                let mut cursor = node.walk();
                let base = node
                    .named_children(&mut cursor)
                    .find(|c| !is_java_type_trivia(c.kind()) && c.kind() != "type_arguments")?;
                node = base;
            }
            "array_type" => node = node.child_by_field_name("element")?,
            "field_access" => node = node.child_by_field_name("object")?,
            "scoped_identifier" => node = node.child_by_field_name("scope")?,
            _ => return None,
        }
    }
}

// Suppresses lowercase package prefixes (e.g. `java.util.Collections.EMPTY_LIST`,
// `java.util.Arrays.asList(...)`, `java.util.Objects::nonNull`) while still letting lowercase
// static-imported field receivers (`out.checkError`, `defaultConfig.MAX_RETRIES`,
// `defaultConfig.http.send()`) trigger `import static ...*` retention.
pub(super) fn is_java_package_prefix_in_field_access<'a>(
    node: Node<'a>,
    mut ancestors: Option<&[Node<'a>]>,
    src: &[u8],
) -> bool {
    if !node_text(node, src).trim().starts_with(char::is_lowercase) {
        return false;
    }
    let mut cur = node;
    let mut depth = 0usize;
    while depth < MAX_AST_DEPTH {
        let (Some(parent), rest) = pop_parent(cur, ancestors) else {
            break;
        };
        if parent.kind() != "field_access"
            || parent
                .child_by_field_name("object")
                .is_none_or(|obj| obj.id() != cur.id())
        {
            break;
        }
        let (gp, _) = pop_parent(parent, rest);
        let is_chained_owner = is_chained_java_field_access(parent, gp)
            || gp.is_some_and(|gp| {
                gp.kind() == "method_reference"
                    && split_java_method_reference(gp)
                        .is_some_and(|(lhs, _)| lhs.id() == parent.id())
            });
        if is_chained_owner
            && parent.child_by_field_name("field").is_some_and(|f| {
                let text = node_text(f, src).trim();
                text.starts_with(char::is_uppercase)
                    && (text.chars().any(char::is_lowercase) || depth >= 1)
            })
        {
            return true;
        }
        cur = parent;
        ancestors = rest;
        depth += 1;
    }
    false
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/treesitter/java_scope.rs"]
mod tests;
