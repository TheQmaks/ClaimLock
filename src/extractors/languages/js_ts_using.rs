use std::collections::HashMap;

use tree_sitter::Node;

use super::js_ts_rebindings::{first_non_comment_named_child, unwrap_js_lhs_wrapper};
use super::js_ts_strings::decode_js_string_literal;
use super::{MAX_AST_DEPTH, MAX_SYMBOL_NESTING_DEPTH, node_text};

pub(crate) enum JsDeclRhsRequire<'tree> {
    TopLevel(Node<'tree>),
    Scoped,
}

pub(crate) fn has_js_lexical_for_kind(for_in: Node<'_>) -> bool {
    matches!(
        for_in.child_by_field_name("kind").map(|k| k.kind()),
        Some("const" | "let" | "using")
    ) || {
        let mut cur = for_in.walk();
        for_in
            .children(&mut cur)
            .any(|c| !c.is_named() && matches!(c.kind(), "let" | "const" | "using"))
    }
}

pub(crate) fn is_js_var_for_in(node: Node<'_>) -> bool {
    if node.kind() != "for_in_statement" {
        return false;
    }
    node.child_by_field_name("kind")
        .is_some_and(|k| k.kind() == "var")
        || {
            let mut cur = node.walk();
            node.children(&mut cur)
                .any(|c| !c.is_named() && c.kind() == "var")
        }
}

pub(super) fn is_ts_using_assignment(node: Node<'_>) -> bool {
    if node.kind() != "assignment_expression" {
        return false;
    }
    let mut cur = node.walk();
    node.children(&mut cur).any(|c| c.kind() == "using")
}

fn ts_using_seq_root_with_ancestors<'tree>(
    mut node: Node<'tree>,
    ancestors: Option<&[Node<'tree>]>,
) -> (Node<'tree>, usize) {
    let mut idx = ancestors.map_or(0, <[Node<'tree>]>::len);
    for _ in 0..MAX_AST_DEPTH {
        let Some(parent) = step_ancestor(node, ancestors, &mut idx) else {
            break;
        };
        if matches!(parent.kind(), "sequence_expression" | "await_expression") {
            node = parent;
        } else {
            idx = idx.saturating_add(usize::from(ancestors.is_some()));
            break;
        }
    }
    (node, idx)
}

fn step_ancestor<'tree>(
    cur: Node<'tree>,
    ancestors: Option<&[Node<'tree>]>,
    idx: &mut usize,
) -> Option<Node<'tree>> {
    if let Some(chain) = ancestors {
        if *idx == 0 {
            return None;
        }
        *idx -= 1;
        Some(chain[*idx])
    } else {
        cur.parent()
    }
}

fn unwrap_await_expr(node: Node<'_>) -> Node<'_> {
    if node.kind() == "await_expression" {
        first_non_comment_named_child(node).unwrap_or(node)
    } else {
        node
    }
}

pub(super) struct TsUsingAssign<'tree> {
    pub(super) assign: Node<'tree>,
    pub(super) await_expr: Option<Node<'tree>>,
}

pub(super) fn ts_using_assign_inline_prefixes<'tree>(
    assign: Node<'tree>,
    assign_await: Option<Node<'tree>>,
    first_await: Option<Node<'tree>>,
    first_assign: Node<'tree>,
) -> Vec<Node<'tree>> {
    let mut out = Vec::new();
    let await_parent = assign_await.or(first_await);
    if let Some(await_expr) = await_parent {
        let mut cur = await_expr.walk();
        if let Some(kw) = await_expr.children(&mut cur).find(|c| c.kind() == "await") {
            out.push(kw);
        }
    }
    let has_own_using = {
        let mut cur = assign.walk();
        assign.children(&mut cur).any(|c| c.kind() == "using")
    };
    if !has_own_using {
        let mut cur = first_assign.walk();
        if let Some(kw) = first_assign
            .children(&mut cur)
            .find(|c| c.kind() == "using")
        {
            out.push(kw);
        }
    }
    out
}

/// Collects all `assignment_expression` items belonging to a TypeScript `using` / `await using`
/// declaration along with their enclosing `await_expression` (without calling `Node::parent()`).
pub(super) fn collect_ts_using_assignments_with_await(node: Node<'_>) -> Vec<TsUsingAssign<'_>> {
    let expr = match node.kind() {
        "expression_statement" => match first_non_comment_named_child(node) {
            Some(inner) => inner,
            None => return Vec::new(),
        },
        "assignment_expression" | "await_expression" | "sequence_expression" => node,
        _ => return Vec::new(),
    };
    let mut out = Vec::new();
    let initial_await = (expr.kind() == "await_expression").then_some(expr);
    let mut stack = vec![(unwrap_await_expr(expr), 0usize, initial_await)];
    while let Some((item, depth, cur_await)) = stack.pop() {
        if item.kind() == "sequence_expression" && depth < MAX_AST_DEPTH {
            let start = stack.len();
            let mut cur = item.walk();
            for child in item.named_children(&mut cur) {
                if child.kind() != "comment" {
                    stack.push((child, depth + 1, cur_await));
                }
            }
            stack[start..].reverse();
            continue;
        }
        let own_await = (item.kind() == "await_expression").then_some(item);
        let assign = unwrap_await_expr(item);
        let await_expr = own_await.or(cur_await);
        if out.is_empty() {
            if !is_ts_using_assignment(assign) {
                return Vec::new();
            }
            out.push(TsUsingAssign { assign, await_expr });
        } else if assign.kind() == "assignment_expression" {
            out.push(TsUsingAssign { assign, await_expr });
        }
    }
    out
}

/// Collects all `assignment_expression` items belonging to a TypeScript `using` / `await using`
/// declaration (including multi-declarator `sequence_expression` lists and `for (using ...)`).
pub(super) fn collect_ts_using_assignments(node: Node<'_>) -> Vec<Node<'_>> {
    collect_ts_using_assignments_with_await(node)
        .into_iter()
        .map(|entry| entry.assign)
        .collect()
}

#[cfg(test)]
pub(super) fn is_ts_using_part(assign: Node<'_>) -> bool {
    is_ts_using_part_with_ancestors(assign, None, None).is_some()
}

fn is_ts_using_part_with_ancestors<'tree>(
    assign: Node<'tree>,
    ancestors: Option<&[Node<'tree>]>,
    cache: Option<&mut HashMap<usize, bool>>,
) -> Option<(Node<'tree>, usize)> {
    if assign.kind() != "assignment_expression" {
        return None;
    }
    if is_ts_using_assignment(assign) {
        return Some(ts_using_seq_root_with_ancestors(assign, ancestors));
    }
    let (root, root_idx) = ts_using_seq_root_with_ancestors(assign, ancestors);
    (root.id() != assign.id() && is_ts_using_seq_root_cached(root, cache))
        .then_some((root, root_idx))
}

/// Flattens nested `sequence_expression`/`await_expression` nodes top-down without calling
/// `Node::parent()` (which is `O(k)` per child on flat sequences in tree-sitter).
pub(super) fn collect_seq_or_await_items(
    root: Node<'_>,
    depth: usize,
) -> Vec<(Node<'_>, usize, bool)> {
    let mut out = Vec::new();
    let mut stack = vec![(root, depth, is_ts_using_seq_root_cached(root, None))];
    while let Some((node, d, is_using)) = stack.pop() {
        if d > MAX_AST_DEPTH {
            continue;
        }
        let stk_start = stack.len();
        let mut cur = node.walk();
        for child in node.named_children(&mut cur) {
            match child.kind() {
                "comment" => {}
                "sequence_expression" | "await_expression" => {
                    stack.push((child, d + 1, is_using));
                }
                "assignment_expression" => {
                    out.push((child, d + 1, is_using || is_ts_using_assignment(child)));
                }
                _ => out.push((child, d + 1, false)),
            }
        }
        stack[stk_start..].reverse();
    }
    out
}

fn is_ts_using_seq_root_cached(
    mut cur: Node<'_>,
    cache: Option<&mut HashMap<usize, bool>>,
) -> bool {
    let mut seen = Vec::new();
    let mut completed = false;
    let mut cached_res = None;
    for _ in 0..=MAX_AST_DEPTH {
        if !matches!(cur.kind(), "sequence_expression" | "await_expression") {
            completed = true;
            break;
        }
        if let Some(map) = cache.as_deref()
            && let Some(&res) = map.get(&cur.id())
        {
            cached_res = Some(res);
            completed = true;
            break;
        }
        if cache.is_some() {
            seen.push(cur.id());
        }
        let Some(first) = first_non_comment_named_child(cur) else {
            cached_res = Some(false);
            completed = true;
            break;
        };
        cur = first;
    }
    let is_using = cached_res.unwrap_or_else(|| is_ts_using_assignment(cur));
    if completed && let Some(map) = cache {
        for id in seen {
            map.insert(id, is_using);
        }
    }
    is_using
}

/// Classifies a `require(...)` `call_expression` when it is the direct (or member/subscript-chained)
/// RHS of a `lexical_declaration`, `variable_declaration`, `using_declaration`, or TS `using` statement.
#[cfg(test)]
pub(crate) fn classify_js_decl_rhs_require<'tree>(
    node: Node<'tree>,
    src: &[u8],
) -> Option<JsDeclRhsRequire<'tree>> {
    classify_js_decl_rhs_require_with_ancestors(node, None, src, None)
}

pub(crate) fn classify_js_decl_rhs_require_with_ancestors<'tree>(
    node: Node<'tree>,
    ancestors: Option<&[Node<'tree>]>,
    src: &[u8],
    using_seq_cache: Option<&mut HashMap<usize, bool>>,
) -> Option<JsDeclRhsRequire<'tree>> {
    let idx = ancestors.map_or(0, <[Node<'tree>]>::len);
    classify_js_decl_rhs_from(node, 0, ancestors, idx, src, using_seq_cache)
}

/// Classifies a static `import(...)` `call_expression` inside an `await_expression` forming the
/// direct (or member/subscript-chained) RHS of a JS/TS declaration or TS `using` statement.
#[cfg(test)]
pub(crate) fn classify_js_decl_rhs_dynamic_import<'tree>(
    node: Node<'tree>,
    src: &[u8],
) -> Option<JsDeclRhsRequire<'tree>> {
    classify_js_decl_rhs_dynamic_import_with_ancestors(node, None, src, None)
}

pub(crate) fn classify_js_decl_rhs_dynamic_import_with_ancestors<'tree>(
    mut node: Node<'tree>,
    ancestors: Option<&[Node<'tree>]>,
    src: &[u8],
    using_seq_cache: Option<&mut HashMap<usize, bool>>,
) -> Option<JsDeclRhsRequire<'tree>> {
    let mut depth = 0usize;
    let mut idx = ancestors.map_or(0, <[Node<'tree>]>::len);
    while depth < MAX_SYMBOL_NESTING_DEPTH {
        let parent = step_ancestor(node, ancestors, &mut idx)?;
        let node_id = node.id();
        if parent.kind() == "await_expression"
            && first_non_comment_named_child(parent).is_some_and(|c| c.id() == node_id)
        {
            return classify_js_decl_rhs_from(parent, depth, ancestors, idx, src, using_seq_cache);
        }
        if unwrap_js_lhs_wrapper(parent).is_some_and(|inner| inner.id() == node_id) {
            node = parent;
            depth += 1;
        } else {
            return None;
        }
    }
    None
}

fn classify_js_decl_rhs_from<'tree>(
    mut node: Node<'tree>,
    mut depth: usize,
    ancestors: Option<&[Node<'tree>]>,
    mut idx: usize,
    src: &[u8],
    using_seq_cache: Option<&mut HashMap<usize, bool>>,
) -> Option<JsDeclRhsRequire<'tree>> {
    while depth < MAX_SYMBOL_NESTING_DEPTH {
        let parent = step_ancestor(node, ancestors, &mut idx)?;
        let node_id = node.id();
        match parent.kind() {
            k if k != "member_expression"
                && k != "subscript_expression"
                && unwrap_js_lhs_wrapper(parent).is_some_and(|inner| inner.id() == node_id) =>
            {
                node = parent;
                depth += 1;
            }
            "member_expression"
                if parent
                    .child_by_field_name("object")
                    .is_some_and(|o| o.id() == node_id) =>
            {
                node = parent;
                depth += 1;
            }
            "subscript_expression"
                if parent
                    .child_by_field_name("object")
                    .is_some_and(|o| o.id() == node_id)
                    && parent
                        .child_by_field_name("index")
                        .and_then(|idx| extract_js_static_subscript_key(idx, src))
                        .is_some() =>
            {
                node = parent;
                depth += 1;
            }
            "variable_declarator" => {
                if parent
                    .child_by_field_name("value")
                    .is_none_or(|v| v.id() != node_id)
                {
                    return None;
                }
                let gp = step_ancestor(parent, ancestors, &mut idx)?;
                if !matches!(
                    gp.kind(),
                    "lexical_declaration" | "variable_declaration" | "using_declaration"
                ) {
                    return None;
                }
                let ggp = step_ancestor(gp, ancestors, &mut idx);
                return Some(
                    if ggp.is_some_and(|p| matches!(p.kind(), "program" | "export_statement")) {
                        JsDeclRhsRequire::TopLevel(node)
                    } else {
                        JsDeclRhsRequire::Scoped
                    },
                );
            }
            "assignment_expression"
                if parent
                    .child_by_field_name("right")
                    .is_some_and(|r| r.id() == node_id) =>
            {
                let parent_anc = ancestors.map(|chain| &chain[..idx]);
                let (cur, cur_idx) =
                    is_ts_using_part_with_ancestors(parent, parent_anc, using_seq_cache)?;
                let mut cur_anc_idx = cur_idx;
                let stmt = step_ancestor(cur, parent_anc, &mut cur_anc_idx);
                let is_top = stmt.is_some_and(|p| {
                    p.kind() == "expression_statement"
                        && step_ancestor(p, parent_anc, &mut cur_anc_idx)
                            .is_some_and(|gp| gp.kind() == "program")
                });
                return Some(if is_top {
                    JsDeclRhsRequire::TopLevel(node)
                } else {
                    JsDeclRhsRequire::Scoped
                });
            }
            _ => return None,
        }
    }
    None
}

/// Extracts the static string/template-literal module specifier from a `require('...')` call.
pub(crate) fn extract_js_static_require_arg(call_node: Node<'_>, src: &[u8]) -> Option<String> {
    if call_node.kind() != "call_expression" {
        return None;
    }
    let callee = call_node.child_by_field_name("function")?;
    if callee.kind() != "identifier" || node_text(callee, src).trim() != "require" {
        return None;
    }
    let args = call_node.child_by_field_name("arguments")?;
    extract_js_static_string_arg(args, src, false)
}

/// Extracts the static string/template-literal module specifier from a dynamic `import('...')`
/// call (including TS `import('./mod').Type` query calls).
pub(crate) fn extract_js_static_dynamic_import_arg(
    call_node: Node<'_>,
    src: &[u8],
) -> Option<String> {
    if call_node.kind() != "call_expression" {
        return None;
    }
    let callee = call_node.child_by_field_name("function")?;
    if callee.kind() != "import" {
        return None;
    }
    let args = call_node.child_by_field_name("arguments")?;
    extract_js_static_string_arg(args, src, true)
}

fn extract_js_static_string_arg(
    args: Node<'_>,
    src: &[u8],
    allow_extra_args: bool,
) -> Option<String> {
    let mut acur = args.walk();
    let mut arg_iter = args
        .named_children(&mut acur)
        .filter(|c| c.kind() != "comment");
    let first = arg_iter.next()?;
    if !allow_extra_args && arg_iter.next().is_some() {
        return None;
    }
    let module = match first.kind() {
        "string" => decode_js_string_literal(node_text(first, src)),
        "template_string" => {
            let mut tcur = first.walk();
            if first
                .named_children(&mut tcur)
                .any(|c| c.kind() == "template_substitution")
            {
                return None;
            }
            decode_js_string_literal(node_text(first, src))
        }
        _ => return None,
    };
    (!module.is_empty()).then_some(module)
}

pub(crate) fn member_expr_property(node: Node<'_>) -> Option<Node<'_>> {
    let mut cur = node.walk();
    node.children_by_field_name("property", &mut cur).last()
}

pub(crate) fn extract_js_static_subscript_key(mut node: Node<'_>, src: &[u8]) -> Option<String> {
    for _ in 0..MAX_SYMBOL_NESTING_DEPTH {
        if let Some(inner) = unwrap_js_lhs_wrapper(node) {
            node = inner;
        } else {
            break;
        }
    }
    let key = match node.kind() {
        "string" => decode_js_string_literal(node_text(node, src)),
        "template_string" => {
            let mut cur = node.walk();
            if node
                .named_children(&mut cur)
                .any(|c| c.kind() == "template_substitution")
            {
                return None;
            }
            decode_js_string_literal(node_text(node, src))
        }
        "number" => node_text(node, src).trim().to_owned(),
        _ => return None,
    };
    (!key.is_empty()).then_some(key)
}

fn peel_js_member_and_subscript_chain<'tree>(
    mut node: Node<'tree>,
    src: &[u8],
) -> Option<(Node<'tree>, Vec<String>, usize)> {
    let mut props = Vec::new();
    let mut depth = 0usize;
    loop {
        if depth >= MAX_SYMBOL_NESTING_DEPTH {
            return None;
        }
        if let Some(inner) = unwrap_js_lhs_wrapper(node) {
            node = inner;
            depth += 1;
            continue;
        }
        match node.kind() {
            "member_expression" => {
                let prop = node_text(member_expr_property(node)?, src).trim();
                if prop.is_empty() {
                    return None;
                }
                props.push(prop.to_owned());
                node = node.child_by_field_name("object")?;
                depth += 1;
            }
            "subscript_expression" => {
                let index = node.child_by_field_name("index")?;
                props.push(extract_js_static_subscript_key(index, src)?);
                node = node.child_by_field_name("object")?;
                depth += 1;
            }
            _ => break,
        }
    }
    Some((node, props, depth))
}

fn format_module_member_target(module: String, mut props: Vec<String>) -> String {
    if props.is_empty() {
        return module;
    }
    props.reverse();
    format!("{module}.{}", props.join("."))
}

pub(crate) fn extract_js_dynamic_import_rhs_target(node: Node<'_>, src: &[u8]) -> Option<String> {
    let (node, props, mut depth) = peel_js_member_and_subscript_chain(node, src)?;
    if node.kind() != "await_expression" {
        return None;
    }
    let mut inner = first_non_comment_named_child(node)?;
    while let Some(unwrapped) = unwrap_js_lhs_wrapper(inner) {
        if depth >= MAX_SYMBOL_NESTING_DEPTH {
            return None;
        }
        inner = unwrapped;
        depth += 1;
    }
    let module = extract_js_static_dynamic_import_arg(inner, src)?;
    Some(format_module_member_target(module, props))
}

/// Resolves a TS `import('./mod')` or `import('./mod').Member` node inside a type position to
/// `mod.Member` (or `mod` when bare or in a runtime dynamic `import('./mod')` expression).
#[cfg(test)]
pub(crate) fn extract_ts_import_dep_target(call_node: Node<'_>, src: &[u8]) -> Option<String> {
    extract_ts_import_dep_target_with_ancestors(call_node, None, src)
}

pub(crate) fn extract_ts_import_dep_target_with_ancestors(
    call_node: Node<'_>,
    ancestors: Option<&[Node<'_>]>,
    src: &[u8],
) -> Option<String> {
    let module = extract_js_static_dynamic_import_arg(call_node, src)?;
    let mut props = Vec::new();
    let mut cur = call_node;
    let mut idx = ancestors.map_or(0, <[Node<'_>]>::len);
    for _ in 0..MAX_SYMBOL_NESTING_DEPTH {
        let Some(parent) = step_ancestor(cur, ancestors, &mut idx) else {
            break;
        };
        if parent.kind() == "member_expression"
            && parent
                .child_by_field_name("object")
                .is_some_and(|o| o.id() == cur.id())
        {
            if let Some(prop) = member_expr_property(parent) {
                let text = node_text(prop, src).trim();
                if !text.is_empty() {
                    props.push(text);
                }
            }
            cur = parent;
        } else {
            idx = idx.saturating_add(usize::from(ancestors.is_some()));
            break;
        }
    }
    let remaining = ancestors.map(|chain| &chain[..idx]);
    if !props.is_empty() && is_ts_type_context(cur, remaining) {
        return Some(format!("{module}.{}", props.join(".")));
    }
    Some(module)
}

fn is_ts_type_context<'a>(mut cur: Node<'a>, ancestors: Option<&[Node<'a>]>) -> bool {
    let mut idx = ancestors.map_or(0, <[Node<'_>]>::len);
    for _ in 0..MAX_AST_DEPTH {
        let Some(parent) = step_ancestor(cur, ancestors, &mut idx) else {
            return false;
        };
        let cur_id = cur.id();
        match parent.kind() {
            "type_annotation"
            | "type_alias_declaration"
            | "interface_declaration"
            | "type_arguments"
            | "type_parameters"
            | "type_query"
            | "lookup_type"
            | "union_type"
            | "intersection_type"
            | "array_type"
            | "tuple_type"
            | "parenthesized_type"
            | "function_type"
            | "constructor_type"
            | "conditional_type"
            | "object_type"
            | "property_signature"
            | "method_signature"
            | "abstract_method_signature"
            | "call_signature"
            | "construct_signature"
            | "index_signature"
            | "implements_clause"
            | "extends_type_clause"
            | "type_predicate"
            | "asserts_annotation"
            | "readonly_type"
            | "rest_type"
            | "optional_type"
            | "template_literal_type"
            | "mapped_type_clause"
            | "infer_type"
            | "type_constraint" => return true,
            "as_expression" | "satisfies_expression" => {
                return first_non_comment_named_child(parent).is_some_and(|f| f.id() != cur_id);
            }
            "type_assertion" => {
                return first_non_comment_named_child(parent).is_some_and(|f| f.id() == cur_id);
            }
            "program"
            | "statement_block"
            | "expression_statement"
            | "lexical_declaration"
            | "variable_declaration"
            | "using_declaration"
            | "return_statement"
            | "await_expression"
            | "call_expression"
            | "new_expression"
            | "arrow_function"
            | "function_declaration"
            | "function_expression"
            | "method_definition"
            | "assignment_expression"
            | "sequence_expression"
            | "object"
            | "array"
            | "jsx_expression" => return false,
            _ => cur = parent,
        }
    }
    false
}

pub(crate) fn extract_cjs_require_target(node: Node<'_>, src: &[u8]) -> Option<String> {
    let (node, props, _) = peel_js_member_and_subscript_chain(node, src)?;
    let module = extract_js_static_require_arg(node, src)?;
    Some(format_module_member_target(module, props))
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/languages/js_ts_using.rs"]
mod tests;
