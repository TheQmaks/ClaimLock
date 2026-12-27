use tree_sitter::Node;

use crate::extractors::languages::{
    LanguageId, MAX_AST_DEPTH, has_js_lexical_for_kind, is_go_short_decl_clause,
    is_go_struct_composite_literal_field_key, is_java_type_trivia, is_js_var_for_in, node_text,
    strip_rust_raw_ident,
};

use super::ParsedSource;
use super::deps_budget::pop_parent;
use super::java_scope::{java_qualified_new_receiver, split_java_method_reference};

pub(super) fn is_reference_ident_with_ancestors(
    lang_id: LanguageId,
    node: Node<'_>,
    ancestors: Option<&[Node<'_>]>,
) -> bool {
    match lang_id {
        LanguageId::Python => node.kind() == "identifier",
        LanguageId::TypeScript | LanguageId::Tsx | LanguageId::JavaScript => matches!(
            node.kind(),
            "identifier" | "type_identifier" | "shorthand_property_identifier"
        ),
        LanguageId::Go => {
            let (parent, _) = pop_parent(node, ancestors);
            node.kind() == "package_identifier"
                || (matches!(node.kind(), "identifier" | "iota")
                    && parent.is_some_and(|p| {
                        p.kind() == "selector_expression"
                            && p.child_by_field_name("operand")
                                .is_some_and(|op| op.id() == node.id())
                    }))
        }
        LanguageId::Rust | LanguageId::Java => {
            matches!(node.kind(), "identifier" | "type_identifier")
        }
    }
}

#[cfg(test)]
pub(super) fn is_non_import_identifier_position(node: Node<'_>, src: &[u8]) -> bool {
    is_non_import_ident_pos_with_ancestors(node, None, src, None)
}

pub(super) fn is_non_import_ident_pos_with_ancestors(
    node: Node<'_>,
    ancestors: Option<&[Node<'_>]>,
    src: &[u8],
    parsed: Option<&ParsedSource>,
) -> bool {
    let (Some(parent), parent_ancestors) = pop_parent(node, ancestors) else {
        return false;
    };
    let node_id = node.id();
    if is_non_import_member_or_module_position(node, parent, parent_ancestors, src, parsed) {
        return true;
    }
    match parent.kind() {
        "scoped_identifier" | "scoped_type_identifier" => {
            if is_inside_java_non_type_module_directive(parent, parent_ancestors) {
                return true;
            }
            if let Some(name) = parent.child_by_field_name("name") {
                name.id() == node_id
            } else {
                // tree-sitter-java's `scoped_type_identifier` has no field names;
                // only the leftmost non-comment, non-annotation named child is a root reference.
                let mut cursor = parent.walk();
                parent
                    .named_children(&mut cursor)
                    .find(|c| !is_java_type_trivia(c.kind()))
                    .is_some_and(|first| first.id() != node_id)
            }
        }
        "type_parameter" => parent
            .child_by_field_name("name")
            .map_or_else(|| node.kind() == "type_identifier", |n| n.id() == node_id),
        "infer_type" => {
            node.kind() == "type_identifier"
                && first_non_comment_named_child(parent).is_some_and(|first| first.id() == node_id)
        }
        "jsx_opening_element" | "jsx_closing_element" | "jsx_self_closing_element" => {
            is_jsx_intrinsic_tag_name(node, parent, src)
        }
        "type" | "generic_type" | "splat_type"
            if is_python_type_decl_name(node, parent, parent_ancestors) =>
        {
            true
        }
        kind if DECL_NAME_OWNERS.contains(&kind) => {
            let mut cur = parent.walk();
            parent
                .children_by_field_name("name", &mut cur)
                .any(|n| n.id() == node_id)
        }
        _ => {
            let check_java_new = matches!(
                parent.kind(),
                "generic_type" | "annotated_type" | "object_creation_expression"
            ) && parsed.is_none_or(|p| p.lang_id() == LanguageId::Java);
            let skip_py_paren = parent.kind() == "parenthesized_expression"
                && parsed.is_some_and(|p| p.lang_id() != LanguageId::Python);
            if matches!(
                parent.kind(),
                "tuple" | "list" | "parenthesized_expression" | "list_splat"
            ) {
                return !skip_py_paren
                    && is_inside_python_as_target_with_ancestors(parent, parent_ancestors);
            }
            (check_java_new && is_qualified_java_new_type_name(node, ancestors))
                || (!skip_py_paren
                    && is_binding_pattern_position(node, parent, parent_ancestors, src))
        }
    }
}

fn is_non_import_member_or_module_position(
    node: Node<'_>,
    parent: Node<'_>,
    parent_ancestors: Option<&[Node<'_>]>,
    src: &[u8],
    parsed: Option<&ParsedSource>,
) -> bool {
    let node_id = node.id();
    match parent.kind() {
        "package_clause"
        | "lifetime"
        | "label"
        | "labeled_statement"
        | "break_statement"
        | "continue_statement"
        | "jsx_namespace_name"
        | "requires_module_directive"
        | "exports_module_directive"
        | "opens_module_directive"
        | "global_statement"
        | "nonlocal_statement" => true,
        "receiver_parameter" => node.kind() == "identifier",
        "switch_label" => node.kind() == "identifier" && node_text(node, src).trim() == "default",
        "attribute" => parent
            .child_by_field_name("attribute")
            .is_some_and(|n| n.id() == node_id),
        "member_expression" | "nested_identifier" => {
            let mut cur = parent.walk();
            parent
                .children_by_field_name("property", &mut cur)
                .any(|n| n.id() == node_id)
        }
        "selector_expression" | "field_expression" | "field_access" => parent
            .child_by_field_name("field")
            .is_some_and(|n| n.id() == node_id),
        "method_invocation" => {
            parent.child_by_field_name("object").is_some()
                && parent
                    .child_by_field_name("name")
                    .is_some_and(|n| n.id() == node_id)
        }
        "method_reference" => {
            split_java_method_reference(parent).is_some_and(|(_, rhs)| rhs.id() == node_id)
        }
        "element_value_pair" => parent
            .child_by_field_name("key")
            .is_some_and(|n| n.id() == node_id),
        "keyword_argument" | "qualified_type" | "nested_type_identifier" => parent
            .child_by_field_name("name")
            .is_some_and(|n| n.id() == node_id),
        "keyword_pattern" => {
            first_non_comment_named_child(parent).is_some_and(|n| n.id() == node_id)
        }
        "dotted_name" => is_non_import_dotted_name(node, parent, parent_ancestors),
        "export_specifier" | "except_clause" => parent
            .child_by_field_name("alias")
            .is_some_and(|n| n.id() == node_id),
        "literal_element" => {
            let go_types = (matches!(node.kind(), "identifier" | "iota")
                && pop_parent(parent, parent_ancestors)
                    .0
                    .is_some_and(|ke| ke.kind() == "keyed_element"))
            .then(|| parsed.and_then(ParsedSource::go_type_index))
            .flatten();
            is_go_struct_composite_literal_field_key(node, parent, src, || go_types.as_deref())
        }
        _ => false,
    }
}

fn is_inside_java_non_type_module_directive<'a>(
    mut cur: Node<'a>,
    mut ancestors: Option<&[Node<'a>]>,
) -> bool {
    for _ in 0..MAX_AST_DEPTH {
        let (Some(parent), rest) = pop_parent(cur, ancestors) else {
            return false;
        };
        match parent.kind() {
            "requires_module_directive" | "exports_module_directive" | "opens_module_directive" => {
                return true;
            }
            "scoped_identifier" => {
                cur = parent;
                ancestors = rest;
            }
            _ => return false,
        }
    }
    false
}

fn is_qualified_java_new_type_name<'a>(
    mut cur: Node<'a>,
    mut ancestors: Option<&[Node<'a>]>,
) -> bool {
    for _ in 0..MAX_AST_DEPTH {
        let (Some(parent), rest) = pop_parent(cur, ancestors) else {
            return false;
        };
        match parent.kind() {
            "generic_type" | "annotated_type" => {
                let mut pcur = parent.walk();
                let is_base = parent
                    .named_children(&mut pcur)
                    .find(|c| !is_java_type_trivia(c.kind()) && c.kind() != "type_arguments")
                    .is_some_and(|base| base.id() == cur.id());
                if !is_base {
                    return false;
                }
                cur = parent;
                ancestors = rest;
            }
            "object_creation_expression" => {
                return parent
                    .child_by_field_name("type")
                    .is_some_and(|t| t.id() == cur.id())
                    && java_qualified_new_receiver(parent).is_some();
            }
            _ => return false,
        }
    }
    false
}

fn first_non_comment_named_child(parent: Node<'_>) -> Option<Node<'_>> {
    let mut cursor = parent.walk();
    parent
        .named_children(&mut cursor)
        .find(|c| c.kind() != "comment")
}

fn is_jsx_intrinsic_tag_name(node: Node<'_>, parent: Node<'_>, src: &[u8]) -> bool {
    node.kind() == "identifier"
        && parent
            .child_by_field_name("name")
            .is_some_and(|n| n.id() == node.id())
        && node_text(node, src)
            .trim()
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_lowercase)
}

fn is_non_import_dotted_name(
    node: Node<'_>,
    parent: Node<'_>,
    parent_ancestors: Option<&[Node<'_>]>,
) -> bool {
    let mut cursor = parent.walk();
    let mut non_comment = parent
        .named_children(&mut cursor)
        .filter(|c| c.kind() != "comment");
    let Some(first) = non_comment.next() else {
        return false;
    };
    if first.id() != node.id() {
        return true;
    }
    // PEP 634: a bare 1-identifier `dotted_name` inside a match/case pattern position is a local
    // capture binding, whereas `class_pattern` class names and `dict_pattern` keys remain refs.
    non_comment.next().is_none()
        && pop_parent(parent, parent_ancestors).0.is_some_and(|gp| {
            matches!(
                gp.kind(),
                "case_pattern"
                    | "union_pattern"
                    | "keyword_pattern"
                    | "list_pattern"
                    | "tuple_pattern"
            )
        })
}

fn is_inside_python_as_target_with_ancestors<'a>(
    mut cur: Node<'a>,
    mut ancestors: Option<&[Node<'a>]>,
) -> bool {
    for _ in 0..MAX_AST_DEPTH {
        let (Some(parent), rest) = pop_parent(cur, ancestors) else {
            return false;
        };
        match parent.kind() {
            "as_pattern_target" => return true,
            "tuple" | "list" | "parenthesized_expression" | "list_splat" => {
                cur = parent;
                ancestors = rest;
            }
            _ => return false,
        }
    }
    false
}

fn is_binding_pattern_position(
    node: Node<'_>,
    parent: Node<'_>,
    parent_ancestors: Option<&[Node<'_>]>,
    src: &[u8],
) -> bool {
    let node_id = node.id();
    let is_lowercase = node.kind() == "identifier"
        && strip_rust_raw_ident(node_text(node, src).trim())
            .trim_start_matches('_')
            .chars()
            .next()
            .is_some_and(char::is_lowercase);
    match parent.kind() {
        "parameters"
        | "lambda_parameters"
        | "inferred_parameters"
        | "list_splat_pattern"
        | "dictionary_splat_pattern"
        | "splat_pattern"
        | "as_pattern_target"
        | "formal_parameters"
        | "array_pattern"
        | "rest_pattern"
        | "mut_pattern"
        | "ref_pattern" => true,
        "typed_parameter" | "type_pattern" | "record_pattern_component" => {
            node.kind() == "identifier"
        }
        "closure_parameters" => node.kind() == "identifier" && is_lowercase,
        "let_declaration" | "let_condition" | "match_pattern" => {
            is_rust_refutable_binding(parent, node_id, is_lowercase)
        }
        "required_parameter" | "optional_parameter" => {
            parent
                .child_by_field_name("pattern")
                .is_some_and(|n| n.id() == node_id)
                || parent
                    .child_by_field_name("name")
                    .is_some_and(|n| n.id() == node_id)
        }
        "parameter" | "variadic_parameter" | "for_expression" => {
            (is_lowercase || has_direct_mut_specifier(parent))
                && parent
                    .child_by_field_name("pattern")
                    .is_some_and(|n| n.id() == node_id)
        }
        "lambda_expression" => parent
            .child_by_field_name("parameters")
            .is_some_and(|n| n.id() == node_id),
        "arrow_function" | "catch_clause" => parent
            .child_by_field_name("parameter")
            .is_some_and(|n| n.id() == node_id),
        "pair_pattern" => parent
            .child_by_field_name("value")
            .is_some_and(|n| n.id() == node_id),
        "assignment"
        | "assignment_pattern"
        | "for_statement"
        | "for_in_clause"
        | "short_var_declaration" => parent
            .child_by_field_name("left")
            .is_some_and(|n| n.id() == node_id),
        "for_in_statement" => {
            (has_js_lexical_for_kind(parent) || is_js_var_for_in(parent))
                && parent
                    .child_by_field_name("left")
                    .is_some_and(|n| n.id() == node_id)
        }
        "expression_list" => is_go_binding_expr_list(parent, parent_ancestors),
        "named_expression" => parent
            .child_by_field_name("name")
            .is_some_and(|n| n.id() == node_id),
        "as_pattern" => parent.child_by_field_name("alias").map_or_else(
            || {
                node.kind() == "identifier"
                    && first_non_comment_named_child(parent)
                        .is_some_and(|first| first.id() != node_id)
            },
            |n| n.id() == node_id,
        ),
        _ => is_nested_binding_pattern(node_id, parent, parent_ancestors, is_lowercase),
    }
}

fn has_direct_mut_specifier(owner: Node<'_>) -> bool {
    let mut cur = owner.walk();
    owner
        .children(&mut cur)
        .any(|c| c.kind() == "mutable_specifier")
}

fn is_rust_refutable_binding(parent: Node<'_>, node_id: usize, is_lowercase: bool) -> bool {
    match parent.kind() {
        "let_declaration" => {
            (is_lowercase
                || (parent.child_by_field_name("alternative").is_none()
                    && has_direct_mut_specifier(parent)))
                && parent
                    .child_by_field_name("pattern")
                    .is_some_and(|n| n.id() == node_id)
        }
        "let_condition" => {
            is_lowercase
                && parent
                    .child_by_field_name("pattern")
                    .is_some_and(|n| n.id() == node_id)
        }
        "match_pattern" => {
            is_lowercase
                && parent
                    .child_by_field_name("condition")
                    .is_none_or(|c| c.id() != node_id)
        }
        _ => false,
    }
}

fn is_go_binding_expr_list(parent: Node<'_>, parent_ancestors: Option<&[Node<'_>]>) -> bool {
    pop_parent(parent, parent_ancestors)
        .0
        .is_some_and(|gp| match gp.kind() {
            "short_var_declaration" => gp
                .child_by_field_name("left")
                .is_some_and(|l| l.id() == parent.id()),
            "range_clause" | "receive_statement" => {
                is_go_short_decl_clause(gp)
                    && gp
                        .child_by_field_name("left")
                        .is_some_and(|l| l.id() == parent.id())
            }
            "type_switch_statement" | "type_switch_guard" => gp
                .child_by_field_name("alias")
                .is_some_and(|a| a.id() == parent.id()),
            _ => false,
        })
}

fn is_nested_binding_pattern(
    node_id: usize,
    parent: Node<'_>,
    parent_ancestors: Option<&[Node<'_>]>,
    is_lowercase: bool,
) -> bool {
    match parent.kind() {
        "captured_pattern" => {
            first_non_comment_named_child(parent).is_some_and(|first| first.id() == node_id)
                || is_inside_binding_pattern(parent, parent_ancestors, is_lowercase)
        }
        "field_pattern" => {
            parent
                .child_by_field_name("pattern")
                .is_some_and(|n| n.id() == node_id)
                && is_inside_binding_pattern(parent, parent_ancestors, is_lowercase)
        }
        "tuple_struct_pattern" => {
            parent
                .child_by_field_name("type")
                .is_none_or(|t| t.id() != node_id)
                && is_inside_binding_pattern(parent, parent_ancestors, is_lowercase)
        }
        "tuple_pattern" | "list_pattern" | "pattern_list" | "slice_pattern"
        | "reference_pattern" | "or_pattern" => {
            is_inside_binding_pattern(parent, parent_ancestors, is_lowercase)
        }
        "tuple" | "list" | "parenthesized_expression" | "list_splat" => {
            is_inside_python_as_target_with_ancestors(parent, parent_ancestors)
        }
        _ => false,
    }
}

// Walks enclosing destructuring wrappers to determine whether a pattern belongs to an
// irrefutable binding (`let`, parameter, `for`) or a lowercase binding inside a refutable
// `match`/`if let`/`let else` arm (keeping uppercase unit variants/constants as import refs).
fn is_inside_binding_pattern<'a>(
    mut cur: Node<'a>,
    mut ancestors: Option<&[Node<'a>]>,
    allow_refutable_lowercase: bool,
) -> bool {
    for _ in 0..MAX_AST_DEPTH {
        let (Some(parent), rest) = pop_parent(cur, ancestors) else {
            return false;
        };
        let cur_id = cur.id();
        let has_field = |field: &str| {
            parent
                .child_by_field_name(field)
                .is_some_and(|n| n.id() == cur_id)
        };
        match parent.kind() {
            "tuple_pattern"
            | "list_pattern"
            | "pattern_list"
            | "slice_pattern"
            | "ref_pattern"
            | "mut_pattern"
            | "reference_pattern"
            | "captured_pattern"
            | "array_pattern"
            | "rest_pattern"
            | "list_splat_pattern"
            | "dictionary_splat_pattern"
            | "or_pattern" => {}
            "pair_pattern" if has_field("value") => {}
            "assignment_pattern" if has_field("left") => {}
            "field_pattern" if has_field("pattern") => {}
            "struct_pattern" | "tuple_struct_pattern" if !has_field("type") => {}
            "let_declaration" | "let_condition" | "parameter" | "for_expression"
            | "variadic_parameter" => {
                return allow_refutable_lowercase && has_field("pattern");
            }
            "match_pattern" => return allow_refutable_lowercase && !has_field("condition"),
            "required_parameter" | "optional_parameter" => return has_field("pattern"),
            "assignment" | "for_statement" | "for_in_clause" => {
                return has_field("left");
            }
            "for_in_statement" => {
                return (has_js_lexical_for_kind(parent) || is_js_var_for_in(parent))
                    && has_field("left");
            }
            "variable_declarator" | "default_parameter" => return has_field("name"),
            "catch_clause" => return has_field("parameter"),
            "closure_parameters" => return allow_refutable_lowercase,
            "parameters" | "lambda_parameters" | "formal_parameters" | "as_pattern_target" => {
                return true;
            }
            _ => return false,
        }
        cur = parent;
        ancestors = rest;
    }
    false
}

fn is_python_type_decl_name(
    node: Node<'_>,
    parent: Node<'_>,
    parent_ancestors: Option<&[Node<'_>]>,
) -> bool {
    let is_alias_left = |type_node: Node<'_>, anc: Option<&[Node<'_>]>| {
        pop_parent(type_node, anc).0.is_some_and(|alias| {
            alias.kind() == "type_alias_statement"
                && alias
                    .child_by_field_name("left")
                    .is_some_and(|l| l.id() == type_node.id())
        })
    };
    let is_decl_type_param_list = |tp: Node<'_>, anc: Option<&[Node<'_>]>| {
        if tp.kind() != "type_parameter" {
            return false;
        }
        let (Some(owner), owner_anc) = pop_parent(tp, anc) else {
            return false;
        };
        matches!(owner.kind(), "function_definition" | "class_definition")
            || (owner.kind() == "generic_type"
                && matches!(pop_parent(owner, owner_anc), (Some(ty), ty_anc) if is_alias_left(ty, ty_anc)))
    };
    match parent.kind() {
        "type" => {
            if is_alias_left(parent, parent_ancestors) {
                return true;
            }
            let (Some(gp), gp_anc) = pop_parent(parent, parent_ancestors) else {
                return false;
            };
            if is_decl_type_param_list(gp, gp_anc) {
                return true;
            }
            gp.kind() == "constrained_type"
                && first_non_comment_named_child(gp).is_some_and(|lhs| lhs.id() == parent.id())
                && matches!(pop_parent(gp, gp_anc), (Some(ty), ty_anc)
                    if ty.kind() == "type"
                        && matches!(pop_parent(ty, ty_anc), (Some(tp), tp_anc)
                            if is_decl_type_param_list(tp, tp_anc)))
        }
        "splat_type" => matches!(pop_parent(parent, parent_ancestors), (Some(ty), ty_anc)
            if ty.kind() == "type"
                && matches!(pop_parent(ty, ty_anc), (Some(tp), tp_anc)
                    if is_decl_type_param_list(tp, tp_anc))),
        "generic_type" => {
            node.kind() == "identifier"
                && matches!(pop_parent(parent, parent_ancestors), (Some(ty), ty_anc)
                    if ty.kind() == "type" && is_alias_left(ty, ty_anc))
        }
        _ => false,
    }
}

const DECL_NAME_OWNERS: &[&str] = &[
    "function_definition",
    "function_declaration",
    "generator_function_declaration",
    "function_expression",
    "generator_function",
    "function_signature",
    "method_definition",
    "method_signature",
    "abstract_method_signature",
    "property_signature",
    "public_field_definition",
    "field_definition",
    "method_declaration",
    "constructor_declaration",
    "compact_constructor_declaration",
    "annotation_type_element_declaration",
    "enum_constant",
    "variable_declarator",
    "formal_parameter",
    "catch_formal_parameter",
    "enhanced_for_statement",
    "resource",
    "instanceof_expression",
    "default_parameter",
    "typed_default_parameter",
    "function_item",
    "function_signature_item",
    "class_definition",
    "class_declaration",
    "abstract_class_declaration",
    "class",
    "interface_declaration",
    "type_alias_declaration",
    "enum_declaration",
    "enum_assignment",
    "record_declaration",
    "annotation_type_declaration",
    "module_declaration",
    "internal_module",
    "module",
    "struct_item",
    "union_item",
    "enum_item",
    "enum_variant",
    "trait_item",
    "type_item",
    "type_binding",
    "associated_type",
    "const_item",
    "const_parameter",
    "static_item",
    "mod_item",
    "macro_definition",
    "field_declaration",
    "parameter_declaration",
    "variadic_parameter_declaration",
    "type_parameter_declaration",
    "type_spec",
    "type_alias",
    "var_spec",
    "const_spec",
    "mapped_type_clause",
    "index_signature",
    "type_predicate",
];

#[cfg(test)]
#[path = "../../../tests/unit/extractors/treesitter/dep_positions.rs"]
mod tests;
