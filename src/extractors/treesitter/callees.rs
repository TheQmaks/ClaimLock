use std::borrow::Cow;

use tree_sitter::Node;

use crate::extractors::languages::{
    LanguageId, MAX_AST_DEPTH, count_java_array_dimensions, is_java_type_trivia, node_text,
    strip_rust_raw_ident, unwrap_go_generic_callee, unwrap_go_parenthesized,
};

use super::import_lookup::ImportLookup;
use super::java_calls::{canonicalize_java_qual_new_receiver, java_chain_is_type_only};
use super::java_scope::{
    java_has_super_child, java_is_qualified_this, java_qualified_new_receiver,
    split_java_method_reference,
};
use super::noise::{JS_TS_BUILTIN_GLOBAL_RECEIVERS, PRESERVED_RECEIVERS};
use super::rust_local_shadows::RustNs;

pub(super) const MAX_DOT_CHAIN_SEGMENTS: usize = 128;

pub(super) fn extract_call_target(
    lang_id: LanguageId,
    node: Node<'_>,
    src: &[u8],
    imports: ImportLookup<'_>,
) -> Option<String> {
    match lang_id {
        LanguageId::Python => {
            if node.kind() != "call" {
                return None;
            }
            let callee = node.child_by_field_name("function")?;
            canonicalize_dot_callee(callee, src, imports)
        }
        LanguageId::TypeScript | LanguageId::Tsx | LanguageId::JavaScript => match node.kind() {
            "call_expression" => {
                let callee = node.child_by_field_name("function")?;
                canonicalize_dot_callee(callee, src, imports)
            }
            "new_expression" => {
                let ctor = node.child_by_field_name("constructor")?;
                canonicalize_dot_callee(ctor, src, imports)
            }
            _ => None,
        },
        LanguageId::Go => extract_go_call_target(node, src, imports),
        LanguageId::Rust => extract_rust_call_targets(node, src, imports)
            .into_iter()
            .next(),
        LanguageId::Java => extract_java_call_target(node, src, imports),
    }
}

fn extract_go_call_target(node: Node<'_>, src: &[u8], imports: ImportLookup<'_>) -> Option<String> {
    match node.kind() {
        "call_expression" => {
            let unwrapped = unwrap_go_generic_callee(node.child_by_field_name("function")?)?;
            canonicalize_go_callee(unwrapped, src, imports)
        }
        // tree-sitter-go parses 1-type-arg, 1-arg generic calls such as
        // `errors.AsType[*ghAPI.HTTPError](err)` or `o.Some[int](1)` as `type_conversion_expression`
        // whose `type` is an `index_expression`, `index_list_expression`, `generic_type`, or
        // `type_instantiation_expression`.
        "type_conversion_expression" => {
            let ty = unwrap_go_parenthesized(node.child_by_field_name("type")?);
            match ty.kind() {
                "index_expression"
                | "index_list_expression"
                | "generic_type"
                | "type_instantiation_expression" => {
                    canonicalize_go_callee(unwrap_go_generic_callee(ty)?, src, imports)
                }
                _ => None,
            }
        }
        _ => None,
    }
}

fn canonicalize_go_callee(
    callee: Node<'_>,
    src: &[u8],
    imports: ImportLookup<'_>,
) -> Option<String> {
    // tree-sitter-go parses `iota` with node kind `"iota"` rather than `"identifier"`, so handle
    // selector calls rooted at an imported `iota` package (e.g. `iota.T(0)`).
    if callee.kind() == "selector_expression"
        && let Some(op) = callee.child_by_field_name("operand")
        && op.kind() == "iota"
    {
        let method = node_text(callee.child_by_field_name("field")?, src).trim();
        if !method.is_empty() {
            return Some(format!("{}.{method}", imports.get("iota").unwrap_or("*")));
        }
    }
    canonicalize_go_type_callee(callee, src, imports)
}

fn canonicalize_go_type_callee(
    ty: Node<'_>,
    src: &[u8],
    imports: ImportLookup<'_>,
) -> Option<String> {
    match ty.kind() {
        "qualified_type" => {
            let pkg = node_text(ty.child_by_field_name("package")?, src).trim();
            let name = node_text(ty.child_by_field_name("name")?, src).trim();
            if pkg.is_empty() || name.is_empty() {
                return None;
            }
            if let Some(canon) = imports.get(pkg) {
                Some(format!("{canon}.{name}"))
            } else {
                Some(format!("*.{name}"))
            }
        }
        "type_identifier" | "identifier" => {
            let name = node_text(ty, src).trim();
            if name.is_empty() {
                return None;
            }
            Some(imports.get(name).unwrap_or(name).to_owned())
        }
        _ => canonicalize_dot_callee(ty, src, imports),
    }
}

pub(super) fn strip_static_import_prefix(canonical: &str) -> &str {
    canonical.strip_prefix("static ").unwrap_or(canonical)
}

fn extract_java_call_target(
    node: Node<'_>,
    src: &[u8],
    imports: ImportLookup<'_>,
) -> Option<String> {
    match node.kind() {
        "method_invocation" => {
            let name = node_text(node.child_by_field_name("name")?, src).trim();
            if let Some(obj) = node.child_by_field_name("object") {
                let has_super = java_has_super_child(node);
                let type_only = has_super || java_is_qualified_this(obj);
                let target = if has_super {
                    format!("super.{name}")
                } else {
                    name.to_owned()
                };
                canonicalize_dot_receiver_and_method_opts(
                    obj,
                    &target,
                    src,
                    imports,
                    true,
                    type_only,
                    &[],
                )
            } else {
                // Static-imported unqualified calls are handled by `emit_java_static_calls`;
                // never resolve an unqualified Java method call through a non-static type import.
                (!name.is_empty()).then(|| name.to_owned())
            }
        }
        "object_creation_expression" => {
            let ty = node.child_by_field_name("type")?;
            if let Some(recv) = java_qualified_new_receiver(node) {
                let (segs, dims) = collect_java_type_segments(ty, src, MAX_DOT_CHAIN_SEGMENTS)?;
                if dims > 0 {
                    return None;
                }
                return canonicalize_java_qual_new_receiver(recv, &segs.join("."), src, imports);
            }
            canonicalize_java_type_ctor(ty, src, imports)
        }
        "method_reference" => {
            let (lhs, rhs) = split_java_method_reference(node)?;
            let rhs_text = node_text(rhs, src).trim();
            if rhs_text == "new" {
                canonicalize_java_type_ctor(lhs, src, imports)
            } else {
                canonicalize_dot_receiver_and_method_opts(
                    lhs,
                    rhs_text,
                    src,
                    imports,
                    true,
                    false,
                    &[],
                )
            }
        }
        _ => None,
    }
}

pub(super) fn collect_java_type_segments<'a>(
    root: Node<'_>,
    src: &'a [u8],
    max_segs: usize,
) -> Option<(Vec<&'a str>, usize)> {
    let mut dims = 0usize;
    let mut segs: Vec<&'a str> = Vec::new();
    let mut stack = vec![(root, 0usize)];
    while let Some((node, d)) = stack.pop() {
        if d >= MAX_AST_DEPTH {
            return None;
        }
        match node.kind() {
            "array_type" => {
                if let Some(dim_node) = node.child_by_field_name("dimensions") {
                    dims = dims.saturating_add(count_java_array_dimensions(dim_node));
                }
                let elem = node.child_by_field_name("element")?;
                stack.push((elem, d + 1));
            }
            "field_access" => {
                let field = node.child_by_field_name("field")?;
                let obj = node.child_by_field_name("object")?;
                stack.push((field, d + 1));
                stack.push((obj, d + 1));
            }
            "generic_type" | "scoped_type_identifier" | "annotated_type" => {
                let mut children = Vec::new();
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    if !is_java_type_trivia(child.kind()) && child.kind() != "type_arguments" {
                        children.push(child);
                    }
                }
                for child in children.into_iter().rev() {
                    stack.push((child, d + 1));
                }
            }
            "identifier"
            | "type_identifier"
            | "integral_type"
            | "floating_point_type"
            | "boolean_type"
            | "void_type" => {
                let text = node_text(node, src).trim();
                if text.is_empty() || segs.len() >= max_segs {
                    return None;
                }
                segs.push(text);
            }
            _ => return None,
        }
    }

    if segs.is_empty() {
        None
    } else {
        Some((segs, dims))
    }
}

fn canonicalize_java_type_ctor(
    ty: Node<'_>,
    src: &[u8],
    imports: ImportLookup<'_>,
) -> Option<String> {
    let (segs, dims) = collect_java_type_segments(ty, src, MAX_DOT_CHAIN_SEGMENTS)?;
    let shadowed_type = imports
        .java_scope()
        .is_some_and(|scope| scope.has_type_or_type_param(segs[0]));
    let mut out =
        if !shadowed_type && let Some((prefix_len, canon)) = imports.longest_dot_prefix(&segs) {
            let mut resolved = strip_static_import_prefix(&canon).to_owned();
            for tail in &segs[prefix_len..] {
                resolved.push('.');
                resolved.push_str(tail);
            }
            resolved
        } else {
            segs.join(".")
        };
    for _ in 0..dims {
        out.push_str("[]");
    }
    Some(out)
}

fn unwrap_callee_wrapper(mut node: Node<'_>) -> Node<'_> {
    for _ in 0..MAX_AST_DEPTH {
        let next = match node.kind() {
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
            "instantiation_expression" => node.child_by_field_name("function").or_else(|| {
                let mut cur = node.walk();
                node.named_children(&mut cur)
                    .find(|c| c.kind() != "comment" && c.kind() != "type_arguments")
            }),
            _ => None,
        };
        let Some(inner) = next else {
            break;
        };
        node = inner;
    }
    node
}

fn canonicalize_dot_callee(
    callee: Node<'_>,
    src: &[u8],
    imports: ImportLookup<'_>,
) -> Option<String> {
    let callee = unwrap_callee_wrapper(callee);
    match callee.kind() {
        "identifier" | "super" => {
            let name = node_text(callee, src).trim();
            if name.is_empty() {
                return None;
            }
            Some(imports.get(name).unwrap_or(name).to_owned())
        }
        "attribute" => {
            let obj = callee.child_by_field_name("object")?;
            let method = node_text(callee.child_by_field_name("attribute")?, src).trim();
            canonicalize_dot_receiver_and_method(obj, method, src, imports)
        }
        "member_expression" => {
            let obj = callee.child_by_field_name("object")?;
            let mut pcur = callee.walk();
            let prop = callee
                .children_by_field_name("property", &mut pcur)
                .last()?;
            let method = node_text(prop, src).trim();
            canonicalize_dot_receiver_and_method_opts(
                obj,
                method,
                src,
                imports,
                false,
                false,
                JS_TS_BUILTIN_GLOBAL_RECEIVERS,
            )
        }
        "selector_expression" => {
            let obj = callee.child_by_field_name("operand")?;
            let method = node_text(callee.child_by_field_name("field")?, src).trim();
            canonicalize_dot_receiver_and_method(obj, method, src, imports)
        }
        _ => None,
    }
}

fn canonicalize_dot_receiver_and_method(
    receiver: Node<'_>,
    method: &str,
    src: &[u8],
    imports: ImportLookup<'_>,
) -> Option<String> {
    canonicalize_dot_receiver_and_method_opts(receiver, method, src, imports, false, false, &[])
}

pub(super) fn canonicalize_dot_receiver_and_method_opts(
    receiver: Node<'_>,
    method: &str,
    src: &[u8],
    imports: ImportLookup<'_>,
    preserve_uppercase_root: bool,
    type_only_root: bool,
    preserved_globals: &[&str],
) -> Option<String> {
    if method.is_empty() {
        return None;
    }
    let Some(mut chain) = flatten_dot_chain(receiver, src) else {
        return Some(format!("*.{method}"));
    };
    let root = chain[0].as_str();
    let type_only = type_only_root || (preserve_uppercase_root && java_chain_is_type_only(&chain));
    let java_shadowed_val = preserve_uppercase_root
        && !type_only
        && imports
            .java_scope()
            .is_some_and(|scope| scope.has_value(root));
    let java_shadowed_type = preserve_uppercase_root
        && !java_shadowed_val
        && imports
            .java_scope()
            .is_some_and(|scope| scope.has_type_or_type_param(root));
    if !java_shadowed_val
        && !java_shadowed_type
        && let Some((prefix_len, canon)) = imports.longest_dot_prefix(&chain)
    {
        let mut out = strip_static_import_prefix(&canon).to_owned();
        for tail in &chain[prefix_len..] {
            out.push('.');
            out.push_str(tail);
        }
        out.push('.');
        out.push_str(method);
        return Some(out);
    }
    if PRESERVED_RECEIVERS.contains(&root)
        || (preserved_globals.contains(&root) && !imports.is_shadowed(root))
        || (preserve_uppercase_root
            && !java_shadowed_val
            && (root.chars().next().is_some_and(char::is_uppercase)
                || is_java_package_qualified_type_chain(&chain)))
    {
        chain.push(method.to_owned());
        return Some(chain.join("."));
    }
    Some(format!("*.{method}"))
}

// Preserves Java package-qualified static receivers (`com.v1.Security`, `java.util.Objects`,
// `java.io.IO`, `java.lang.System.out`) while still wildcarding lowercase local chains
// (`req.user`, `localVar.ALL_CAPS`).
fn is_java_package_qualified_type_chain(chain: &[String]) -> bool {
    let Some(first_upper) = chain
        .iter()
        .position(|seg| seg.chars().next().is_some_and(char::is_uppercase))
    else {
        return false;
    };
    if first_upper == 0 {
        return true;
    }
    let type_seg = &chain[first_upper];
    type_seg.chars().any(char::is_lowercase) || first_upper >= 2
}

pub(super) fn flatten_dot_chain(mut node: Node<'_>, src: &[u8]) -> Option<Vec<String>> {
    let mut parts_rev = Vec::new();
    let mut depth = 0usize;
    loop {
        if parts_rev.len() >= MAX_DOT_CHAIN_SEGMENTS || depth >= MAX_AST_DEPTH {
            return None;
        }
        node = unwrap_callee_wrapper(node);
        depth += 1;
        match node.kind() {
            "identifier" | "type_identifier" | "this" | "super" | "self" => {
                let t = node_text(node, src).trim();
                if t.is_empty() {
                    return None;
                }
                parts_rev.push(t.to_owned());
                parts_rev.reverse();
                return Some(parts_rev);
            }
            "generic_type" | "scoped_type_identifier" | "annotated_type" => {
                let remaining = MAX_DOT_CHAIN_SEGMENTS - parts_rev.len();
                let (segs, dims) = collect_java_type_segments(node, src, remaining)?;
                if dims > 0 {
                    return None;
                }
                let mut out: Vec<String> = segs.into_iter().map(str::to_owned).collect();
                parts_rev.reverse();
                out.extend(parts_rev);
                return Some(out);
            }
            _ => {
                let (member_field, receiver_field) = dot_chain_member_fields(node.kind())?;
                let is_java_super = node.kind() == "field_access" && java_has_super_child(node);
                let mut mcur = node.walk();
                let member = node.children_by_field_name(member_field, &mut mcur).last();
                if let Some(m) = member {
                    parts_rev.push(node_text(m, src).trim().to_owned());
                } else if !is_java_super {
                    return None;
                }
                if is_java_super && member.is_none_or(|m| m.kind() != "super") {
                    if parts_rev.len() >= MAX_DOT_CHAIN_SEGMENTS {
                        return None;
                    }
                    parts_rev.push("super".to_owned());
                }
                node = node.child_by_field_name(receiver_field)?;
            }
        }
    }
}

fn dot_chain_member_fields(kind: &str) -> Option<(&'static str, &'static str)> {
    match kind {
        "attribute" => Some(("attribute", "object")),
        "member_expression" => Some(("property", "object")),
        "selector_expression" => Some(("field", "operand")),
        "field_expression" => Some(("field", "value")),
        "field_access" => Some(("field", "object")),
        _ => None,
    }
}

pub(super) fn extract_rust_call_targets(
    node: Node<'_>,
    src: &[u8],
    imports: ImportLookup<'_>,
) -> Vec<String> {
    match node.kind() {
        "call_expression" => node
            .child_by_field_name("function")
            .map_or_else(Vec::new, |callee| {
                canonicalize_rust_callee_all(callee, src, imports, false)
            }),
        "macro_invocation" => node
            .child_by_field_name("macro")
            .map_or_else(Vec::new, |mac| {
                canonicalize_rust_callee_all(mac, src, imports, true)
                    .into_iter()
                    .map(|name| format!("{name}!"))
                    .collect()
            }),
        _ => Vec::new(),
    }
}

fn unwrap_rust_callee(mut callee: Node<'_>) -> Option<Node<'_>> {
    for _ in 0..MAX_AST_DEPTH {
        callee = match callee.kind() {
            "generic_function" => callee.child_by_field_name("function")?,
            "parenthesized_expression" => {
                let mut cur = callee.walk();
                callee
                    .named_children(&mut cur)
                    .find(|c| !matches!(c.kind(), "line_comment" | "block_comment"))?
            }
            _ => return Some(callee),
        };
    }
    None
}

fn canonicalize_rust_callee_all(
    callee: Node<'_>,
    src: &[u8],
    imports: ImportLookup<'_>,
    is_macro: bool,
) -> Vec<String> {
    let Some(callee) = unwrap_rust_callee(callee) else {
        return Vec::new();
    };
    let ns = if is_macro {
        RustNs::Macro
    } else {
        RustNs::Value
    };
    match callee.kind() {
        "identifier" => {
            let name = strip_rust_raw_ident(node_text(callee, src).trim());
            match imports.resolve_rust_ns_ident_all(name, ns) {
                Some(resolved) if !resolved.is_empty() => {
                    resolved.into_iter().map(Cow::into_owned).collect()
                }
                _ => vec![name.to_owned()],
            }
        }
        "scoped_identifier" => {
            let Some((segments, has_leading_colons)) = collect_rust_scoped_segments(callee, src)
            else {
                return Vec::new();
            };
            if !has_leading_colons {
                let resolved = imports.resolve_rust_scoped_all(&segments, ns);
                if !resolved.is_empty() {
                    return resolved;
                }
            }
            let joined = segments.join("::");
            vec![if has_leading_colons {
                format!("::{joined}")
            } else {
                joined
            }]
        }
        "field_expression" => {
            let (Some(receiver), Some(field_node)) = (
                callee.child_by_field_name("value"),
                callee.child_by_field_name("field"),
            ) else {
                return Vec::new();
            };
            let method = strip_rust_raw_ident(node_text(field_node, src).trim());
            if !method.is_empty()
                && let Some(chain) = flatten_dot_chain(receiver, src)
                && let Some(canons) = imports.resolve_rust_ns_ident_all(&chain[0], RustNs::Value)
                && canons.len() > 1
            {
                let mut out = Vec::with_capacity(canons.len());
                for canon in canons {
                    let mut entry = canon.into_owned();
                    for tail in &chain[1..] {
                        entry.push('.');
                        entry.push_str(tail);
                    }
                    entry.push('.');
                    entry.push_str(method);
                    out.push(entry);
                }
                return out;
            }
            canonicalize_dot_receiver_and_method(receiver, method, src, imports)
                .into_iter()
                .collect()
        }
        _ => Vec::new(),
    }
}

pub(super) fn collect_rust_scoped_segments<'a>(
    mut node: Node<'_>,
    src: &'a [u8],
) -> Option<(Vec<&'a str>, bool)> {
    let mut rev: Vec<&'a str> = Vec::new();
    let mut depth = 0usize;
    let mut has_leading_colons = false;

    loop {
        if depth >= MAX_AST_DEPTH || rev.len() >= MAX_DOT_CHAIN_SEGMENTS {
            return None;
        }
        depth += 1;
        match node.kind() {
            "scoped_identifier" | "scoped_type_identifier" => {
                let name = node.child_by_field_name("name")?;
                let seg = strip_rust_raw_ident(node_text(name, src).trim());
                if seg.is_empty() {
                    return None;
                }
                rev.push(seg);
                if let Some(path) = node.child_by_field_name("path") {
                    node = path;
                } else {
                    has_leading_colons = true;
                    break;
                }
            }
            "generic_type" | "generic_type_with_turbofish" | "reference_type" | "pointer_type" => {
                node = node.child_by_field_name("type")?;
            }
            "bracketed_type" => {
                let mut cursor = node.walk();
                node = node
                    .named_children(&mut cursor)
                    .find(|c| !matches!(c.kind(), "line_comment" | "block_comment"))?;
            }
            "qualified_type" => {
                node = node.child_by_field_name("alias")?;
            }
            "dynamic_type" | "abstract_type" => {
                node = node.child_by_field_name("trait")?;
            }
            "array_type" | "tuple_type" | "unit_type" | "function_type" | "never_type"
                if !rev.is_empty() =>
            {
                rev.push("*");
                break;
            }
            "identifier" | "type_identifier" | "crate" | "self" | "super" | "metavariable"
            | "primitive_type" => {
                let seg = strip_rust_raw_ident(node_text(node, src).trim());
                if seg.is_empty() {
                    return None;
                }
                rev.push(seg);
                break;
            }
            _ => return None,
        }
    }

    if rev.is_empty() {
        return None;
    }
    rev.reverse();
    Some((rev, has_leading_colons))
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/treesitter/callees.rs"]
mod tests;
