use tree_sitter::Node;

use crate::extractors::languages::{
    CachedSymbolIndex, CachedSymbolMatch, LanguageId, MAX_AST_DEPTH, decode_js_string_literal,
    node_text, unwrap_go_parenthesized,
};

use super::ParsedSource;

/// On-demand member/parameter lookup for selectors not stored in the file-wide symbol index:
/// - Rust struct/union fields and enum variants (`#Struct.field`, `#Struct::field`, `#Enum::Variant`)
/// - Go struct fields including embedded fields (`#Struct.Field`)
/// - TypeScript/JavaScript function & method parameters (`#fn.param`, `#Cls.method.param`)
pub(super) fn resolve_lazy_member_candidates(
    parsed: &ParsedSource,
    index: &CachedSymbolIndex,
    selector: &str,
) -> Vec<CachedSymbolMatch> {
    let root = parsed.root_node();
    let src = parsed.source_bytes();
    match parsed.lang_id() {
        LanguageId::Rust => resolve_rust_member_candidates(index, root, src, selector),
        LanguageId::Go => resolve_go_struct_field_candidates(index, root, src, selector),
        LanguageId::TypeScript | LanguageId::Tsx | LanguageId::JavaScript => {
            resolve_js_ts_param_candidates(index, root, src, selector)
        }
        _ => Vec::new(),
    }
}

fn split_rust_member_selector(selector: &str) -> Option<(&str, &str)> {
    let dot_idx = selector.rfind('.');
    let colon_idx = selector.rfind("::");
    let (parent, member) = match (dot_idx, colon_idx) {
        (Some(d), Some(c)) if c > d => (&selector[..c], &selector[c + 2..]),
        (Some(d), _) => (&selector[..d], &selector[d + 1..]),
        (None, Some(c)) => (&selector[..c], &selector[c + 2..]),
        (None, None) => return None,
    };
    (!parent.is_empty() && !member.is_empty()).then_some((parent, member))
}

fn resolve_rust_member_candidates(
    index: &CachedSymbolIndex,
    root: Node<'_>,
    src: &[u8],
    selector: &str,
) -> Vec<CachedSymbolMatch> {
    let Some((parent_raw, member_name)) = split_rust_member_selector(selector) else {
        return Vec::new();
    };
    let normalized_parent = parent_raw
        .contains("::")
        .then(|| parent_raw.replace("::", "."));
    let Some(parent_matches) = index
        .get(parent_raw)
        .or_else(|| normalized_parent.as_deref().and_then(|p| index.get(p)))
    else {
        return Vec::new();
    };

    let mut out = Vec::new();
    for m in parent_matches {
        let Some(primary) = m.resolve_primary(root) else {
            continue;
        };
        let (expected_body, expected_item, has_value_field) = match primary.kind() {
            "struct_item" | "union_item" => ("field_declaration_list", "field_declaration", false),
            "enum_item" => ("enum_variant_list", "enum_variant", true),
            _ => continue,
        };
        let Some(body) = primary.child_by_field_name("body") else {
            continue;
        };
        if body.kind() != expected_body {
            continue;
        }
        let mut pending_attrs = Vec::new();
        let mut cur = body.walk();
        for child in body.children(&mut cur) {
            match child.kind() {
                "attribute_item" => pending_attrs.push(child),
                "line_comment" | "block_comment" => {}
                kind if kind == expected_item => {
                    let attrs = std::mem::take(&mut pending_attrs);
                    if child
                        .child_by_field_name("name")
                        .is_some_and(|n| node_text(n, src) == member_name)
                    {
                        let val_node = has_value_field
                            .then(|| child.child_by_field_name("value"))
                            .flatten();
                        out.push(CachedSymbolMatch::with_prefix(child, &attrs, val_node));
                    }
                }
                _ if child.is_named() => pending_attrs.clear(),
                _ => {}
            }
        }
    }
    out
}

fn extract_go_embedded_field_name<'src>(mut ty: Node<'_>, src: &'src [u8]) -> Option<&'src str> {
    for _ in 0..MAX_AST_DEPTH {
        ty = unwrap_go_parenthesized(ty);
        match ty.kind() {
            "pointer_type" => {
                let mut cur = ty.walk();
                ty = ty
                    .named_children(&mut cur)
                    .find(|c| c.kind() != "comment")?;
            }
            "generic_type" => {
                ty = ty.child_by_field_name("type")?;
            }
            "type_identifier" => {
                let name = node_text(ty, src).trim();
                return (!name.is_empty()).then_some(name);
            }
            "qualified_type" => {
                return ty
                    .child_by_field_name("name")
                    .map(|n| node_text(n, src).trim())
                    .filter(|s| !s.is_empty());
            }
            _ => return None,
        }
    }
    None
}

fn resolve_go_struct_field_candidates(
    index: &CachedSymbolIndex,
    root: Node<'_>,
    src: &[u8],
    selector: &str,
) -> Vec<CachedSymbolMatch> {
    let Some((parent_sel, field_name)) = selector.rsplit_once('.') else {
        return Vec::new();
    };
    if parent_sel.is_empty() || field_name.is_empty() {
        return Vec::new();
    }
    let Some(parent_matches) = index.get(parent_sel) else {
        return Vec::new();
    };

    let mut out = Vec::new();
    for m in parent_matches {
        let Some(primary) = m.resolve_primary(root) else {
            continue;
        };
        let Some(raw_ty) = primary.child_by_field_name("type") else {
            continue;
        };
        let ty = unwrap_go_parenthesized(raw_ty);
        if ty.kind() != "struct_type" {
            continue;
        }
        let mut tcur = ty.walk();
        let Some(field_list) = ty
            .named_children(&mut tcur)
            .find(|c| c.kind() == "field_declaration_list")
        else {
            continue;
        };
        let mut fcur = field_list.walk();
        for field in field_list
            .named_children(&mut fcur)
            .filter(|c| c.kind() == "field_declaration")
        {
            let mut ncur = field.walk();
            let mut saw_named = false;
            let mut matched = false;
            for name_node in field.children_by_field_name("name", &mut ncur) {
                saw_named = true;
                if node_text(name_node, src) == field_name {
                    matched = true;
                    break;
                }
            }
            if !saw_named
                && let Some(ft) = field.child_by_field_name("type")
                && extract_go_embedded_field_name(ft, src) == Some(field_name)
            {
                matched = true;
            }
            if matched {
                out.push(CachedSymbolMatch::new(field, None));
            }
        }
    }
    out
}

fn first_non_comment_named_child(node: Node<'_>) -> Option<Node<'_>> {
    let mut cur = node.walk();
    node.named_children(&mut cur)
        .find(|c| c.kind() != "comment")
}

fn unwrap_js_expr_wrapper(node: Node<'_>) -> Option<Node<'_>> {
    match node.kind() {
        "parenthesized_expression" => first_non_comment_named_child(node),
        "type_assertion" => {
            let mut cur = node.walk();
            node.named_children(&mut cur)
                .filter(|c| c.kind() != "comment")
                .last()
        }
        "as_expression" | "satisfies_expression" | "non_null_expression" => node
            .child_by_field_name("expression")
            .or_else(|| first_non_comment_named_child(node)),
        _ => None,
    }
}

fn unwrap_js_ts_callable(primary: Node<'_>) -> Option<Node<'_>> {
    let mut node = match primary.kind() {
        "export_statement" => {
            let inner = primary
                .child_by_field_name("declaration")
                .or_else(|| first_non_comment_named_child(primary))?;
            if inner.kind() == "ambient_declaration" {
                inner
                    .child_by_field_name("declaration")
                    .or_else(|| first_non_comment_named_child(inner))?
            } else {
                inner
            }
        }
        "ambient_declaration" => primary
            .child_by_field_name("declaration")
            .or_else(|| first_non_comment_named_child(primary))?,
        "variable_declarator" | "public_field_definition" | "field_definition" => {
            primary.child_by_field_name("value")?
        }
        "assignment_expression" => primary.child_by_field_name("right")?,
        _ => primary,
    };
    for _ in 0..MAX_AST_DEPTH {
        if matches!(
            node.kind(),
            "function_declaration"
                | "generator_function_declaration"
                | "function_signature"
                | "method_definition"
                | "method_signature"
                | "abstract_method_signature"
                | "function_expression"
                | "generator_function"
                | "arrow_function"
        ) {
            return Some(node);
        }
        node = unwrap_js_expr_wrapper(node)?;
    }
    None
}

fn rest_pattern_matches_ident(rest: Node<'_>, src: &[u8], param_name: &str) -> bool {
    let mut cur = rest.walk();
    rest.named_children(&mut cur)
        .find(|c| c.kind() == "identifier")
        .is_some_and(|id| node_text(id, src) == param_name)
}

fn collect_js_ts_object_pattern_matches(
    obj_pat: Node<'_>,
    src: &[u8],
    param_name: &str,
    out: &mut Vec<CachedSymbolMatch>,
) {
    let mut cur = obj_pat.walk();
    for child in obj_pat.named_children(&mut cur) {
        match child.kind() {
            "shorthand_property_identifier_pattern" => {
                if node_text(child, src) == param_name {
                    out.push(CachedSymbolMatch::new(child, None));
                }
            }
            "object_assignment_pattern" => {
                if child
                    .child_by_field_name("left")
                    .is_some_and(|l| node_text(l, src) == param_name)
                {
                    out.push(CachedSymbolMatch::new(
                        child,
                        child.child_by_field_name("right"),
                    ));
                }
            }
            "pair_pattern" => {
                if let Some(key) = child.child_by_field_name("key")
                    && decode_js_string_literal(node_text(key, src)) == param_name
                {
                    let default_val = child
                        .child_by_field_name("value")
                        .filter(|v| v.kind() == "assignment_pattern")
                        .and_then(|v| v.child_by_field_name("right"));
                    out.push(CachedSymbolMatch::new(child, default_val));
                }
            }
            "rest_pattern" if rest_pattern_matches_ident(child, src, param_name) => {
                out.push(CachedSymbolMatch::new(child, None));
            }
            _ => {}
        }
    }
}

fn collect_js_ts_param_matches(
    param: Node<'_>,
    src: &[u8],
    param_name: &str,
    out: &mut Vec<CachedSymbolMatch>,
) {
    match param.kind() {
        "required_parameter" | "optional_parameter" => {
            let Some(pat) = param.child_by_field_name("pattern") else {
                return;
            };
            let default_val = param.child_by_field_name("value");
            match pat.kind() {
                "identifier" if node_text(pat, src) == param_name => {
                    out.push(CachedSymbolMatch::new(param, default_val));
                }
                "rest_pattern" if rest_pattern_matches_ident(pat, src, param_name) => {
                    out.push(CachedSymbolMatch::new(param, None));
                }
                "object_pattern" => {
                    collect_js_ts_object_pattern_matches(pat, src, param_name, out);
                }
                _ => {}
            }
        }
        "identifier" if node_text(param, src) == param_name => {
            out.push(CachedSymbolMatch::new(param, None));
        }
        "assignment_pattern" => {
            let Some(left) = param.child_by_field_name("left") else {
                return;
            };
            match left.kind() {
                "identifier" if node_text(left, src) == param_name => {
                    out.push(CachedSymbolMatch::new(
                        param,
                        param.child_by_field_name("right"),
                    ));
                }
                "object_pattern" => {
                    collect_js_ts_object_pattern_matches(left, src, param_name, out);
                }
                _ => {}
            }
        }
        "rest_pattern" if rest_pattern_matches_ident(param, src, param_name) => {
            out.push(CachedSymbolMatch::new(param, None));
        }
        "object_pattern" => {
            collect_js_ts_object_pattern_matches(param, src, param_name, out);
        }
        _ => {}
    }
}

fn collect_js_ts_callable_params(
    callable: Node<'_>,
    src: &[u8],
    param_name: &str,
    out: &mut Vec<CachedSymbolMatch>,
) {
    if let Some(params) = callable.child_by_field_name("parameters") {
        let mut cur = params.walk();
        for param in params.named_children(&mut cur) {
            collect_js_ts_param_matches(param, src, param_name, out);
        }
    } else if callable.kind() == "arrow_function"
        && let Some(single) = callable.child_by_field_name("parameter")
        && node_text(single, src) == param_name
    {
        out.push(CachedSymbolMatch::new(single, None));
    }
}

fn resolve_js_ts_param_candidates(
    index: &CachedSymbolIndex,
    root: Node<'_>,
    src: &[u8],
    selector: &str,
) -> Vec<CachedSymbolMatch> {
    let Some((parent_sel, param_name)) = selector.rsplit_once('.') else {
        return Vec::new();
    };
    if parent_sel.is_empty() || param_name.is_empty() {
        return Vec::new();
    }
    let Some(parent_matches) = index.get(parent_sel) else {
        return Vec::new();
    };

    let mut out = Vec::new();
    for m in parent_matches {
        let Some(primary) = m.resolve_primary(root) else {
            continue;
        };
        let Some(callable) = unwrap_js_ts_callable(primary) else {
            continue;
        };
        if matches!(
            callable.kind(),
            "function_signature" | "method_signature" | "abstract_method_signature"
        ) {
            for loc in m.prefix_locators() {
                if let Some(ov_node) = loc.resolve(root)
                    && let Some(ov_callable) = unwrap_js_ts_callable(ov_node)
                {
                    collect_js_ts_callable_params(ov_callable, src, param_name, &mut out);
                }
            }
        }
        collect_js_ts_callable_params(callable, src, param_name, &mut out);
    }
    out
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/treesitter/member_lookup.rs"]
mod tests;
