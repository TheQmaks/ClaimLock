use std::collections::BTreeSet;

use tree_sitter::Node;

use crate::errors::ClaimLockError;
use crate::extractors::languages::{CachedSymbolMatch, MAX_AST_DEPTH, node_text};

use super::normalize_helpers::is_python_docstring_expr;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum SigMode {
    Body,
    Signature,
    PyType,
    PyMeta,
}

impl SigMode {
    pub(super) const fn from_flag(signature: bool) -> Self {
        if signature {
            Self::Signature
        } else {
            Self::Body
        }
    }

    pub(super) const fn is_signature(self) -> bool {
        !matches!(self, Self::Body)
    }

    pub(super) const fn is_py_type(self) -> bool {
        matches!(self, Self::PyType)
    }

    pub(super) fn for_python_child(self, node_kind: &str) -> Self {
        if self == Self::Signature && node_kind == "type" {
            Self::PyType
        } else if self == Self::PyType && is_py_non_type_expr_kind(node_kind) {
            Self::PyMeta
        } else {
            self
        }
    }
}

pub(super) fn is_py_non_type_expr_kind(kind: &str) -> bool {
    matches!(
        kind,
        "call"
            | "argument_list"
            | "keyword_argument"
            | "lambda"
            | "list_comprehension"
            | "dictionary_comprehension"
            | "set_comprehension"
            | "generator_expression"
            | "conditional_expression"
    )
}

pub(super) struct PyAnnotatedSplit<'tree> {
    pub(super) is_generic_type: bool,
    pub(super) value_node: Node<'tree>,
    pub(super) base_type_raw: Node<'tree>,
    pub(super) base_type_inner: Node<'tree>,
    pub(super) kept_meta: Vec<Node<'tree>>,
    pub(super) doc_meta_ranges: Vec<(usize, usize)>,
}

/// Inspects a Python `generic_type` or `subscript` node and returns `Some(...)` for any
/// `Annotated[T, meta...]` expression, partitioning PEP 727 `Doc("...")` prose arguments from
/// runtime metadata arguments so runtime metadata is never normalized as a type union.
pub(super) fn split_py_annotated<'tree>(
    node: Node<'tree>,
    src: &[u8],
    comment_kinds: &[&str],
) -> Option<PyAnnotatedSplit<'tree>> {
    let (is_generic_type, value_node, arg_container, args) =
        extract_py_type_app(node, comment_kinds)?;
    if !is_py_named_ref(value_node, src, "Annotated") || args.len() < 2 {
        return None;
    }

    let base_type_raw = args[0];
    let base_type_inner = unwrap_py_type_wrapper(base_type_raw, comment_kinds);
    let mut kept_meta = Vec::new();
    let mut doc_meta_ranges = Vec::new();

    for (idx, &arg) in args.iter().enumerate().skip(1) {
        let inner = unwrap_py_type_wrapper(arg, comment_kinds);
        if is_py_pep727_doc_call(inner, src, comment_kinds) {
            let start = find_preceding_comma_start(
                arg_container,
                args[idx - 1].end_byte(),
                arg.start_byte(),
            )
            .unwrap_or_else(|| arg.start_byte());
            doc_meta_ranges.push((start, arg.end_byte()));
        } else {
            kept_meta.push(arg);
        }
    }

    Some(PyAnnotatedSplit {
        is_generic_type,
        value_node,
        base_type_raw,
        base_type_inner,
        kept_meta,
        doc_meta_ranges,
    })
}

/// Inspects a Python `generic_type` or `subscript` node and returns `Some(...)` when it is an
/// `Annotated[T, ...]` expression containing at least one PEP 727 `Doc("...")` metadata call
/// with a pure string-literal argument.
pub(super) fn split_py_annotated_doc<'tree>(
    node: Node<'tree>,
    src: &[u8],
    comment_kinds: &[&str],
) -> Option<PyAnnotatedSplit<'tree>> {
    split_py_annotated(node, src, comment_kinds).filter(|s| !s.doc_meta_ranges.is_empty())
}

/// Returns `true` when `node` is a Python PEP 604 `|` type union or a
/// `typing.Optional[...]` / `typing.Union[...]` type application.
pub(super) fn is_py_union_type_node(node: Node<'_>, src: &[u8], comment_kinds: &[&str]) -> bool {
    if node.kind() == "union_type" || is_py_pipe_binary_op(node, src) {
        return true;
    }
    let Some((_, value_node, _, args)) = extract_py_type_app(node, comment_kinds) else {
        return false;
    };
    if is_py_named_ref(value_node, src, "Optional") {
        return args.len() == 1;
    }
    if is_py_named_ref(value_node, src, "Union") {
        return !args.is_empty();
    }
    false
}

/// Flattens a Python type union (`A | B`, `Optional[A]`, `Union[A, B]`, and nested
/// combinations including `Annotated[T, Doc(...)]` wrappers) into leaf member nodes
/// plus a flag indicating whether `Optional[...]` contributed an implicit `None`.
pub(super) fn collect_py_union_members<'tree>(
    root: Node<'tree>,
    src: &[u8],
    comment_kinds: &[&str],
) -> Option<(Vec<Node<'tree>>, bool)> {
    if !is_py_union_type_node(root, src, comment_kinds) {
        return None;
    }
    let mut members = Vec::new();
    let mut has_implicit_none = false;
    let mut stack = vec![(root, 0usize)];

    while let Some((raw_node, depth)) = stack.pop() {
        let node = unwrap_py_type_wrapper(raw_node, comment_kinds);
        if depth >= MAX_AST_DEPTH {
            members.push(node);
            continue;
        }
        if let Some(split) = split_py_annotated_doc(node, src, comment_kinds)
            && split.kept_meta.is_empty()
        {
            stack.push((split.base_type_inner, depth + 1));
            continue;
        }
        if node.kind() == "union_type" {
            let mut cur = node.walk();
            let children: Vec<Node<'tree>> = node
                .named_children(&mut cur)
                .filter(|c| !comment_kinds.contains(&c.kind()))
                .collect();
            for child in children.into_iter().rev() {
                stack.push((child, depth + 1));
            }
            continue;
        }
        if is_py_pipe_binary_op(node, src)
            && let (Some(left), Some(right)) = (
                node.child_by_field_name("left"),
                node.child_by_field_name("right"),
            )
        {
            stack.push((right, depth + 1));
            stack.push((left, depth + 1));
            continue;
        }
        if let Some((_, value_node, _, args)) = extract_py_type_app(node, comment_kinds) {
            if is_py_named_ref(value_node, src, "Optional") && args.len() == 1 {
                has_implicit_none = true;
                stack.push((args[0], depth + 1));
                continue;
            }
            if is_py_named_ref(value_node, src, "Union") && !args.is_empty() {
                for &arg in args.iter().rev() {
                    stack.push((arg, depth + 1));
                }
                continue;
            }
        }
        members.push(node);
    }

    Some((members, has_implicit_none))
}

pub(super) fn build_py_annotated_tokens(
    split: &PyAnnotatedSplit<'_>,
    mut emit: impl FnMut(Node<'_>, bool, &mut Vec<String>) -> Result<(), ClaimLockError>,
) -> Result<Vec<String>, ClaimLockError> {
    let mut out = Vec::new();
    if split.kept_meta.is_empty() {
        emit(split.base_type_inner, true, &mut out)?;
        return Ok(out);
    }
    if split.is_generic_type {
        out.push("(generic_type".to_owned());
        emit(split.value_node, false, &mut out)?;
        out.push("(type_parameter".to_owned());
        out.push("[".to_owned());
        emit(split.base_type_raw, true, &mut out)?;
        for &meta in &split.kept_meta {
            out.push(",".to_owned());
            emit(meta, false, &mut out)?;
        }
        out.push("]".to_owned());
        out.push(")".to_owned());
        out.push(")".to_owned());
    } else {
        out.push("(subscript".to_owned());
        emit(split.value_node, false, &mut out)?;
        out.push("[".to_owned());
        emit(split.base_type_raw, true, &mut out)?;
        for &meta in &split.kept_meta {
            out.push(",".to_owned());
            emit(meta, false, &mut out)?;
        }
        out.push("]".to_owned());
        out.push(")".to_owned());
    }
    Ok(out)
}

pub(super) fn build_py_union_tokens(
    node: Node<'_>,
    src: &[u8],
    comment_kinds: &[&str],
    mut emit_member: impl FnMut(Node<'_>, &mut Vec<String>) -> Result<(), ClaimLockError>,
) -> Result<Option<Vec<String>>, ClaimLockError> {
    let Some((members, has_implicit_none)) = collect_py_union_members(node, src, comment_kinds)
    else {
        return Ok(None);
    };
    let mut rendered = BTreeSet::new();
    if has_implicit_none {
        rendered.insert("None".to_owned());
    }
    for member in members {
        let mut buf = Vec::new();
        emit_member(member, &mut buf)?;
        if !buf.is_empty() {
            rendered.insert(buf.join(" "));
        }
    }
    if rendered.len() == 1 {
        return Ok(Some(rendered.into_iter().collect()));
    }
    let mut out = Vec::with_capacity(rendered.len() + 2);
    out.push("(py_union".to_owned());
    out.extend(rendered);
    out.push(")".to_owned());
    Ok(Some(out))
}

/// Returns `true` when `child` is a Python private method (`_helper` or name-mangled `__priv`,
/// including decorated wrappers), while keeping public methods and dunder protocols (`__init__`,
/// `__post_init__`, `__aenter__`, etc.).
pub(super) fn is_python_private_class_method(child: Node<'_>, src: &[u8]) -> bool {
    let def_node = if child.kind() == "decorated_definition" {
        match child.child_by_field_name("definition") {
            Some(def) => def,
            None => return false,
        }
    } else {
        child
    };
    if def_node.kind() != "function_definition" {
        return false;
    }
    let Some(name_node) = def_node.child_by_field_name("name") else {
        return false;
    };
    let name = node_text(name_node, src).trim();
    if !name.starts_with('_') {
        return false;
    }
    !(name.len() >= 4 && name.starts_with("__") && name.ends_with("__"))
}

/// Resolves a Python function/method parameter selector (`fn.param` or `Cls.method.param`)
/// on demand without bloating the file-wide symbol index.
pub(super) fn resolve_python_param_candidates(
    parent_matches: &[CachedSymbolMatch],
    root: Node<'_>,
    src: &[u8],
    param_name: &str,
) -> Vec<CachedSymbolMatch> {
    if param_name.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for m in parent_matches {
        let Some(primary) = m.resolve_primary(root) else {
            continue;
        };
        let def_node = if primary.kind() == "decorated_definition" {
            match primary.child_by_field_name("definition") {
                Some(def) => def,
                None => continue,
            }
        } else {
            primary
        };
        if def_node.kind() != "function_definition" {
            continue;
        }
        let Some(params) = def_node.child_by_field_name("parameters") else {
            continue;
        };
        let mut cursor = params.walk();
        for param in params.children(&mut cursor) {
            if let Some((name, val_node)) = extract_py_param_info(param, src)
                && name == param_name
            {
                out.push(CachedSymbolMatch::new(param, val_node));
            }
        }
    }
    out
}

fn extract_py_param_info<'tree, 'src>(
    param: Node<'tree>,
    src: &'src [u8],
) -> Option<(&'src str, Option<Node<'tree>>)> {
    match param.kind() {
        "identifier" => Some((node_text(param, src), None)),
        "default_parameter" | "typed_default_parameter" => {
            let name_node = param.child_by_field_name("name")?;
            let name = extract_py_param_ident(name_node, src)?;
            Some((name, param.child_by_field_name("value")))
        }
        "typed_parameter" => {
            let mut cur = param.walk();
            for child in param.named_children(&mut cur) {
                if let Some(name) = extract_py_param_ident(child, src) {
                    return Some((name, None));
                }
            }
            None
        }
        "list_splat_pattern" | "dictionary_splat_pattern" => {
            extract_py_param_ident(param, src).map(|name| (name, None))
        }
        _ => None,
    }
}

fn extract_py_param_ident<'src>(node: Node<'_>, src: &'src [u8]) -> Option<&'src str> {
    match node.kind() {
        "identifier" => Some(node_text(node, src)),
        "list_splat_pattern" | "dictionary_splat_pattern" => {
            let mut cur = node.walk();
            node.named_children(&mut cur)
                .find(|c| c.kind() == "identifier")
                .map(|id| node_text(id, src))
        }
        _ => None,
    }
}

fn is_py_pipe_binary_op(node: Node<'_>, src: &[u8]) -> bool {
    node.kind() == "binary_operator"
        && node
            .child_by_field_name("operator")
            .is_some_and(|op| node_text(op, src).trim() == "|")
}

fn is_py_named_ref(node: Node<'_>, src: &[u8], expected: &str) -> bool {
    match node.kind() {
        "identifier" => node_text(node, src).trim() == expected,
        "attribute" => node
            .child_by_field_name("attribute")
            .is_some_and(|attr| node_text(attr, src).trim() == expected),
        _ => false,
    }
}

fn extract_py_type_app<'tree>(
    node: Node<'tree>,
    comment_kinds: &[&str],
) -> Option<(bool, Node<'tree>, Node<'tree>, Vec<Node<'tree>>)> {
    match node.kind() {
        "generic_type" => {
            let mut cur = node.walk();
            let mut named = node
                .named_children(&mut cur)
                .filter(|c| !comment_kinds.contains(&c.kind()));
            let value_node = named.next()?;
            let tp = named.find(|c| c.kind() == "type_parameter")?;
            let mut tp_cur = tp.walk();
            let args: Vec<Node<'tree>> = tp
                .named_children(&mut tp_cur)
                .filter(|c| !comment_kinds.contains(&c.kind()))
                .collect();
            Some((true, value_node, tp, args))
        }
        "subscript" => {
            let value_node = node.child_by_field_name("value")?;
            let mut cur = node.walk();
            let args: Vec<Node<'tree>> = node
                .children_by_field_name("subscript", &mut cur)
                .filter(|c| !comment_kinds.contains(&c.kind()))
                .collect();
            Some((false, value_node, node, args))
        }
        _ => None,
    }
}

fn unwrap_py_type_wrapper<'tree>(node: Node<'tree>, comment_kinds: &[&str]) -> Node<'tree> {
    if node.kind() != "type" {
        return node;
    }
    let mut cur = node.walk();
    node.named_children(&mut cur)
        .find(|c| !comment_kinds.contains(&c.kind()))
        .unwrap_or(node)
}

fn is_py_pep727_doc_call(node: Node<'_>, src: &[u8], comment_kinds: &[&str]) -> bool {
    if node.kind() != "call" {
        return false;
    }
    let Some(func) = node.child_by_field_name("function") else {
        return false;
    };
    if !is_py_named_ref(func, src, "Doc") {
        return false;
    }
    let Some(arg_list) = node.child_by_field_name("arguments") else {
        return false;
    };
    let mut cur = arg_list.walk();
    let mut named_args = arg_list
        .named_children(&mut cur)
        .filter(|c| !comment_kinds.contains(&c.kind()));
    let Some(only_arg) = named_args.next() else {
        return false;
    };
    if named_args.next().is_some() {
        return false;
    }
    if matches!(
        only_arg.kind(),
        "keyword_argument" | "list_splat" | "dictionary_splat"
    ) {
        return false;
    }
    is_python_docstring_expr(only_arg, src, comment_kinds)
}

fn find_preceding_comma_start(
    subscript: Node<'_>,
    prev_arg_end: usize,
    arg_start: usize,
) -> Option<usize> {
    let mut cur = subscript.walk();
    for child in subscript.children(&mut cur) {
        if !child.is_named()
            && child.kind() == ","
            && child.start_byte() >= prev_arg_end
            && child.end_byte() <= arg_start
        {
            return Some(child.start_byte());
        }
    }
    None
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/treesitter/py_signature.rs"]
mod tests;
