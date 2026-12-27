use std::cell::OnceCell;
use std::collections::HashSet;

use tree_sitter::Node;

use super::go_literals::{GoFileTypeIndex, is_go_struct_composite_literal_field_key};
use super::{MAX_AST_DEPTH, node_text};

fn insert_go_ident(raw: &str, out: &mut HashSet<String>) {
    let t = raw.trim();
    if !t.is_empty() && t != "_" {
        out.insert(t.to_owned());
    }
}

fn emit_go_ident<'s>(raw: &'s str, f: &mut impl FnMut(&'s str) -> bool) -> bool {
    let t = raw.trim();
    !t.is_empty() && t != "_" && f(t)
}

fn bump_go_tp_step(steps: &mut usize, max_steps: usize) -> Result<(), ()> {
    *steps = steps.saturating_add(1);
    (*steps <= max_steps).then_some(()).ok_or(())
}

fn visit_go_type_param_names_bounded<'s>(
    owner: Node<'_>,
    src: &'s [u8],
    steps: &mut usize,
    max_steps: usize,
    f: &mut impl FnMut(&'s str) -> bool,
) -> Result<bool, ()> {
    if owner.kind() == "method_declaration"
        && let Some(recv) = owner.child_by_field_name("receiver")
        && visit_go_receiver_type_param_names_bounded(recv, src, steps, max_steps, f)?
    {
        return Ok(true);
    }
    let Some(tp_list) = owner.child_by_field_name("type_parameters") else {
        return Ok(false);
    };
    let mut cur = tp_list.walk();
    for decl in tp_list.named_children(&mut cur) {
        bump_go_tp_step(steps, max_steps)?;
        if decl.kind() != "type_parameter_declaration" {
            continue;
        }
        let mut ncur = decl.walk();
        for name in decl.children_by_field_name("name", &mut ncur) {
            bump_go_tp_step(steps, max_steps)?;
            if emit_go_ident(node_text(name, src), f) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

pub(super) fn visit_go_type_param_names<'s>(
    owner: Node<'_>,
    src: &'s [u8],
    f: &mut impl FnMut(&'s str) -> bool,
) -> bool {
    let mut steps = 0usize;
    visit_go_type_param_names_bounded(owner, src, &mut steps, usize::MAX, f)
        .is_ok_and(|found| found)
}

pub(crate) fn collect_go_type_param_names(owner: Node<'_>, src: &[u8], out: &mut HashSet<String>) {
    visit_go_type_param_names(owner, src, &mut |t| {
        out.insert(t.to_owned());
        false
    });
}

pub(super) fn collect_go_owner_type_params(
    owner: Node<'_>,
    src: &[u8],
    max_steps: usize,
) -> Result<(Option<HashSet<String>>, usize), ()> {
    let mut names = HashSet::new();
    let mut steps = 0usize;
    visit_go_type_param_names_bounded(owner, src, &mut steps, max_steps, &mut |t| {
        names.insert(t.to_owned());
        false
    })?;
    Ok(((!names.is_empty()).then_some(names), steps))
}

#[cfg(test)]
pub(super) fn go_owner_has_type_param(owner: Node<'_>, name: &str, src: &[u8]) -> bool {
    visit_go_type_param_names(owner, src, &mut |t| t == name)
}

pub(super) fn go_owner_has_type_param_bounded(
    owner: Node<'_>,
    name: &str,
    src: &[u8],
    max_steps: usize,
) -> Result<bool, ()> {
    let mut steps = 0usize;
    visit_go_type_param_names_bounded(owner, src, &mut steps, max_steps, &mut |t| t == name)
}

fn visit_go_receiver_type_param_names_bounded<'s>(
    recv: Node<'_>,
    src: &'s [u8],
    steps: &mut usize,
    max_steps: usize,
    f: &mut impl FnMut(&'s str) -> bool,
) -> Result<bool, ()> {
    let mut cur = recv.walk();
    for param in recv.named_children(&mut cur) {
        bump_go_tp_step(steps, max_steps)?;
        if param.kind() != "parameter_declaration" {
            continue;
        }
        let Some(mut ty) = param.child_by_field_name("type") else {
            continue;
        };
        for _ in 0..MAX_AST_DEPTH {
            if !matches!(ty.kind(), "pointer_type" | "parenthesized_type") {
                break;
            }
            let mut tcur = ty.walk();
            let Some(inner) = ty.named_children(&mut tcur).find(|c| c.kind() != "comment") else {
                break;
            };
            ty = inner;
        }
        if ty.kind() != "generic_type" {
            continue;
        }
        let Some(targs) = ty.child_by_field_name("type_arguments") else {
            continue;
        };
        let mut acur = targs.walk();
        for arg in targs.named_children(&mut acur) {
            bump_go_tp_step(steps, max_steps)?;
            match arg.kind() {
                "type_identifier" if emit_go_ident(node_text(arg, src), f) => return Ok(true),
                "type_elem" => {
                    let mut ecur = arg.walk();
                    for c in arg.named_children(&mut ecur) {
                        bump_go_tp_step(steps, max_steps)?;
                        if c.kind() == "comment" {
                            continue;
                        }
                        if c.kind() == "type_identifier" && emit_go_ident(node_text(c, src), f) {
                            return Ok(true);
                        }
                        break;
                    }
                }
                _ => {}
            }
        }
    }
    Ok(false)
}

pub(super) fn unwrap_go_labeled(mut node: Node<'_>) -> Node<'_> {
    for _ in 0..MAX_AST_DEPTH {
        if node.kind() != "labeled_statement" {
            break;
        }
        let mut cur = node.walk();
        let Some(inner) = node
            .named_children(&mut cur)
            .find(|c| !matches!(c.kind(), "label_name" | "comment"))
        else {
            break;
        };
        node = inner;
    }
    node
}

fn collect_go_param_list_names(list: Node<'_>, src: &[u8], out: &mut HashSet<String>) {
    let mut cur = list.walk();
    for param in list.named_children(&mut cur) {
        if matches!(
            param.kind(),
            "parameter_declaration" | "variadic_parameter_declaration"
        ) {
            let mut ncur = param.walk();
            for name in param.children_by_field_name("name", &mut ncur) {
                insert_go_ident(node_text(name, src), out);
            }
        }
    }
}

/// Collects receiver, parameter, and named result variable names for a Go function/method/closure.
/// Per the Go spec, their scope is the function body (not the parameter/result type expressions).
pub(crate) fn collect_go_fn_body_param_names(
    fn_node: Node<'_>,
    src: &[u8],
    out: &mut HashSet<String>,
) {
    if let Some(recv) = fn_node.child_by_field_name("receiver") {
        collect_go_param_list_names(recv, src, out);
    }
    if let Some(params) = fn_node.child_by_field_name("parameters") {
        collect_go_param_list_names(params, src, out);
    }
    if let Some(res) = fn_node.child_by_field_name("result")
        && res.kind() == "parameter_list"
    {
        collect_go_param_list_names(res, src, out);
    }
}

pub(crate) fn collect_go_expr_list_ident_names(
    node: Node<'_>,
    src: &[u8],
    out: &mut HashSet<String>,
) {
    if matches!(node.kind(), "identifier" | "iota") {
        insert_go_ident(node_text(node, src), out);
        return;
    }
    let mut cur = node.walk();
    for child in node.named_children(&mut cur) {
        if matches!(child.kind(), "identifier" | "iota") {
            insert_go_ident(node_text(child, src), out);
        }
    }
}

pub(crate) fn collect_go_spec_names(spec: Node<'_>, src: &[u8], out: &mut HashSet<String>) {
    let mut cur = spec.walk();
    for name in spec.children_by_field_name("name", &mut cur) {
        insert_go_ident(node_text(name, src), out);
    }
}

pub(crate) fn collect_go_type_switch_alias(node: Node<'_>, src: &[u8], out: &mut HashSet<String>) {
    if let Some(alias) = node.child_by_field_name("alias") {
        collect_go_expr_list_ident_names(alias, src, out);
    }
}

/// Returns `true` iff a Go `range_clause` or `receive_statement` uses short declaration (`:=`)
/// rather than plain assignment (`=`).
pub(crate) fn is_go_short_decl_clause(node: Node<'_>) -> bool {
    let mut cur = node.walk();
    node.children(&mut cur)
        .any(|c| !c.is_named() && c.kind() == ":=")
}

pub(crate) fn is_go_lexical_scope_node(kind: &str) -> bool {
    matches!(
        kind,
        "block"
            | "if_statement"
            | "for_statement"
            | "expression_switch_statement"
            | "type_switch_statement"
            | "expression_case"
            | "type_case"
            | "communication_case"
            | "default_case"
    )
}

pub(crate) fn go_scope_has_local_bindings(node: Node<'_>) -> bool {
    if matches!(node.kind(), "type_case" | "default_case")
        && node.parent().is_some_and(|p| {
            p.kind() == "type_switch_statement" && p.child_by_field_name("alias").is_some()
        })
    {
        return true;
    }
    let mut cur = node.walk();
    for raw_child in node.children(&mut cur) {
        let child = unwrap_go_labeled(raw_child);
        match child.kind() {
            "short_var_declaration"
            | "var_declaration"
            | "const_declaration"
            | "type_declaration"
            | "type_switch_guard" => return true,
            "range_clause" | "receive_statement" if is_go_short_decl_clause(child) => return true,
            "for_clause" => {
                if child
                    .child_by_field_name("initializer")
                    .is_some_and(|i| i.kind() == "short_var_declaration")
                {
                    return true;
                }
            }
            "statement_list" => {
                let mut scur = child.walk();
                if child.children(&mut scur).any(|s| {
                    matches!(
                        unwrap_go_labeled(s).kind(),
                        "short_var_declaration"
                            | "var_declaration"
                            | "const_declaration"
                            | "type_declaration"
                    )
                }) {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

pub(crate) fn collect_go_prior_scope_bindings(
    scope_node: Node<'_>,
    src: &[u8],
    stop_before_byte: usize,
    out: &mut HashSet<String>,
) {
    if matches!(scope_node.kind(), "type_case" | "default_case")
        && let Some(parent) = scope_node.parent()
        && parent.kind() == "type_switch_statement"
    {
        let mut tcur = scope_node.walk();
        let after_types = scope_node
            .children_by_field_name("type", &mut tcur)
            .all(|t| t.end_byte() <= stop_before_byte);
        if after_types {
            collect_go_type_switch_alias(parent, src, out);
        }
    }
    let mut cur = scope_node.walk();
    for child in scope_node.children(&mut cur) {
        if child.start_byte() >= stop_before_byte {
            break;
        }
        collect_go_stmt_binding_before(child, src, stop_before_byte, out);
    }
}

fn collect_go_stmt_binding_before(
    raw_node: Node<'_>,
    src: &[u8],
    stop_before_byte: usize,
    out: &mut HashSet<String>,
) {
    let node = unwrap_go_labeled(raw_node);
    match node.kind() {
        "short_var_declaration" | "range_clause" | "receive_statement"
            if node.end_byte() <= stop_before_byte
                && (node.kind() == "short_var_declaration" || is_go_short_decl_clause(node)) =>
        {
            if let Some(left) = node.child_by_field_name("left") {
                collect_go_expr_list_ident_names(left, src, out);
            }
        }
        "type_switch_guard" if node.end_byte() <= stop_before_byte => {
            collect_go_type_switch_alias(node, src, out);
        }
        "for_clause" => {
            if let Some(init) = node.child_by_field_name("initializer")
                && init.end_byte() <= stop_before_byte
                && init.kind() == "short_var_declaration"
                && let Some(left) = init.child_by_field_name("left")
            {
                collect_go_expr_list_ident_names(left, src, out);
            }
        }
        "var_declaration" | "const_declaration" | "type_declaration"
            if node.end_byte() <= stop_before_byte =>
        {
            let mut cur = node.walk();
            for child in node.named_children(&mut cur) {
                match child.kind() {
                    "var_spec" | "const_spec" | "type_spec" | "type_alias" => {
                        collect_go_spec_names(child, src, out);
                    }
                    "var_spec_list" | "const_spec_list" | "type_spec_list" => {
                        let mut lcur = child.walk();
                        for spec in child.named_children(&mut lcur) {
                            collect_go_spec_names(spec, src, out);
                        }
                    }
                    _ => {}
                }
            }
        }
        "statement_list" => {
            let mut cur = node.walk();
            for child in node.children(&mut cur) {
                if child.start_byte() >= stop_before_byte {
                    break;
                }
                collect_go_stmt_binding_before(child, src, stop_before_byte, out);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/languages/go_scope.rs"]
mod tests;

fn is_go_iota_ident_node(node: Node<'_>, src: &[u8]) -> bool {
    node.kind() == "iota" || (node.kind() == "identifier" && node_text(node, src).trim() == "iota")
}

/// Returns `true` when `node` is a Go `iota` reference in an expression position (excluding
/// declarations, selector fields, qualified type names, short-decl LHS, and struct/named
/// composite-literal field keys such as `struct{ iota int }{iota: 1}`).
pub(crate) fn is_go_predeclared_iota_ref<'a>(
    node: Node<'_>,
    src: &[u8],
    get_types: impl FnOnce() -> Option<&'a GoFileTypeIndex>,
) -> bool {
    is_go_iota_ident_node(node, src) && !is_go_non_iota_position(node, src, get_types)
}

fn is_go_non_iota_position<'a>(
    node: Node<'_>,
    src: &[u8],
    get_types: impl FnOnce() -> Option<&'a GoFileTypeIndex>,
) -> bool {
    let Some(parent) = node.parent() else {
        return false;
    };
    let id = node.id();
    match parent.kind() {
        "parameter_declaration"
        | "variadic_parameter_declaration"
        | "type_parameter_declaration"
        | "field_declaration"
        | "const_spec"
        | "var_spec"
        | "type_spec"
        | "type_alias"
        | "method_elem"
        | "function_declaration"
        | "method_declaration" => {
            let mut cur = parent.walk();
            parent
                .children_by_field_name("name", &mut cur)
                .any(|n| n.id() == id)
        }
        "selector_expression" => parent
            .child_by_field_name("field")
            .is_some_and(|f| f.id() == id),
        "qualified_type" => parent
            .child_by_field_name("name")
            .is_some_and(|n| n.id() == id),
        "short_var_declaration" => parent
            .child_by_field_name("left")
            .is_some_and(|l| l.id() == id),
        "type_switch_statement" | "type_switch_guard" => parent
            .child_by_field_name("alias")
            .is_some_and(|a| a.id() == id),
        "expression_list" => parent.parent().is_some_and(|gp| match gp.kind() {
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
        }),
        "literal_element" => is_go_struct_composite_literal_field_key(node, parent, src, get_types),
        _ => false,
    }
}

fn go_param_list_binds_iota(list: Node<'_>, src: &[u8]) -> bool {
    let mut cur = list.walk();
    for param in list.named_children(&mut cur) {
        if matches!(
            param.kind(),
            "parameter_declaration" | "variadic_parameter_declaration"
        ) {
            let mut ncur = param.walk();
            if param
                .children_by_field_name("name", &mut ncur)
                .any(|n| node_text(n, src).trim() == "iota")
            {
                return true;
            }
        }
    }
    false
}

/// Returns `true` when a Go `func_literal` binds `iota` as a parameter or named result,
/// shadowing predeclared `iota` throughout its body block.
pub(crate) fn go_func_literal_shadows_iota_in_body(fn_lit: Node<'_>, src: &[u8]) -> bool {
    fn_lit
        .child_by_field_name("parameters")
        .is_some_and(|p| go_param_list_binds_iota(p, src))
        || fn_lit
            .child_by_field_name("result")
            .filter(|r| r.kind() == "parameter_list")
            .is_some_and(|r| go_param_list_binds_iota(r, src))
}

fn go_expr_list_binds_iota(node: Node<'_>, src: &[u8]) -> bool {
    if is_go_iota_ident_node(node, src) {
        return true;
    }
    let mut cur = node.walk();
    node.named_children(&mut cur)
        .any(|c| is_go_iota_ident_node(c, src))
}

fn go_spec_binds_iota(spec: Node<'_>, src: &[u8]) -> bool {
    let mut cur = spec.walk();
    spec.children_by_field_name("name", &mut cur)
        .any(|n| node_text(n, src).trim() == "iota")
}

fn go_decl_or_list_binds_iota(node: Node<'_>, src: &[u8]) -> bool {
    match node.kind() {
        "var_spec" | "const_spec" | "type_spec" | "type_alias" => go_spec_binds_iota(node, src),
        "var_declaration" | "const_declaration" | "type_declaration" | "var_spec_list"
        | "const_spec_list" | "type_spec_list" => {
            let mut cur = node.walk();
            node.named_children(&mut cur)
                .any(|c| go_decl_or_list_binds_iota(c, src))
        }
        _ => false,
    }
}

/// Returns `true` when a Go `type_spec`/`type_alias` defines `iota`, which in Go is in scope
/// inside its own type definition as well as subsequent statements in the same block.
pub(crate) fn go_type_spec_shadows_iota(node: Node<'_>, src: &[u8]) -> bool {
    matches!(node.kind(), "type_spec" | "type_alias") && go_spec_binds_iota(node, src)
}

/// Returns `true` when a Go `type_case` or `default_case` belongs to a `type_switch_statement`
/// whose alias binds `iota` (shadowing `iota` in the case's body statements after `:`).
pub(crate) fn go_type_case_shadows_iota_body(node: Node<'_>, src: &[u8]) -> bool {
    matches!(node.kind(), "type_case" | "default_case")
        && node.parent().is_some_and(|p| {
            p.kind() == "type_switch_statement"
                && p.child_by_field_name("alias")
                    .is_some_and(|a| go_expr_list_binds_iota(a, src))
        })
}

/// Returns `true` when `child` declares `iota` in a way that shadows predeclared `iota` for
/// subsequent sibling children inside `parent`.
pub(crate) fn go_child_shadows_iota_for_following(
    parent: Node<'_>,
    raw_child: Node<'_>,
    src: &[u8],
) -> bool {
    if !matches!(
        parent.kind(),
        "block"
            | "statement_list"
            | "if_statement"
            | "for_statement"
            | "for_clause"
            | "expression_switch_statement"
            | "type_switch_statement"
            | "expression_case"
            | "type_case"
            | "communication_case"
            | "default_case"
            | "var_declaration"
            | "type_declaration"
            | "var_spec_list"
            | "type_spec_list"
    ) {
        return false;
    }
    let child = unwrap_go_labeled(raw_child);
    match child.kind() {
        "short_var_declaration" => child
            .child_by_field_name("left")
            .is_some_and(|l| go_expr_list_binds_iota(l, src)),
        "range_clause" | "receive_statement" => {
            is_go_short_decl_clause(child)
                && child
                    .child_by_field_name("left")
                    .is_some_and(|l| go_expr_list_binds_iota(l, src))
        }
        "for_clause" => child
            .child_by_field_name("initializer")
            .filter(|i| i.kind() == "short_var_declaration")
            .and_then(|i| i.child_by_field_name("left"))
            .is_some_and(|l| go_expr_list_binds_iota(l, src)),
        "var_declaration" | "const_declaration" | "type_declaration" | "var_spec" | "type_spec"
        | "type_alias" => go_decl_or_list_binds_iota(child, src),
        _ => false,
    }
}

/// Tracks Go lexical `iota` shadowing while walking a single composite AST node's children.
pub(crate) struct GoIotaShadowTracker {
    shadowed: bool,
    shadow_fn_body_id: Option<usize>,
    case_shadows_after_colon: bool,
}

impl GoIotaShadowTracker {
    pub(crate) fn enter(node: Node<'_>, src: &[u8], depth: usize) -> Self {
        let shadowed = (node.kind() == "const_declaration" && depth > 0)
            || go_type_spec_shadows_iota(node, src);
        let shadow_fn_body_id = (!shadowed
            && node.kind() == "func_literal"
            && go_func_literal_shadows_iota_in_body(node, src))
        .then(|| node.child_by_field_name("body").map(|b| b.id()))
        .flatten();
        let case_shadows_after_colon = !shadowed && go_type_case_shadows_iota_body(node, src);
        Self {
            shadowed,
            shadow_fn_body_id,
            case_shadows_after_colon,
        }
    }

    pub(crate) const fn is_shadowed(&self) -> bool {
        self.shadowed
    }

    pub(crate) fn is_shadowed_for_child(&self, child: Node<'_>) -> bool {
        self.shadowed || Some(child.id()) == self.shadow_fn_body_id
    }

    pub(crate) fn advance_after(&mut self, parent: Node<'_>, child: Node<'_>, src: &[u8]) {
        if !self.shadowed
            && ((self.case_shadows_after_colon && !child.is_named() && child.kind() == ":")
                || go_child_shadows_iota_for_following(parent, child, src))
        {
            self.shadowed = true;
        }
    }
}

/// Returns `true` iff `root` contains a reference to the enclosing Go `const` declaration's
/// predeclared `iota`, ignoring declaration/field-key positions and lexically shadowed scopes.
pub(crate) fn contains_go_iota_with_cache<'a>(
    root: Node<'a>,
    file_root: Node<'a>,
    src: &[u8],
    cache: &OnceCell<GoFileTypeIndex>,
) -> bool {
    contains_go_iota_rec(root, src, 0, Some((file_root, cache)))
}

fn contains_go_iota_rec<'a>(
    node: Node<'a>,
    src: &[u8],
    depth: usize,
    type_cache: Option<(Node<'a>, &OnceCell<GoFileTypeIndex>)>,
) -> bool {
    if depth > MAX_AST_DEPTH {
        return false;
    }
    if is_go_predeclared_iota_ref(node, src, || {
        type_cache
            .map(|(file_root, cell)| cell.get_or_init(|| GoFileTypeIndex::build(file_root, src)))
    }) {
        return true;
    }
    let mut tracker = GoIotaShadowTracker::enter(node, src, depth);
    if tracker.is_shadowed() {
        return false;
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if !tracker.is_shadowed_for_child(child)
            && contains_go_iota_rec(child, src, depth + 1, type_cache)
        {
            return true;
        }
        tracker.advance_after(node, child, src);
        if tracker.is_shadowed() {
            break;
        }
    }
    false
}
