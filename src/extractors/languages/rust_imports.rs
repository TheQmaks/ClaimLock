use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use tree_sitter::Node;

use super::{ImportBudget, MAX_AST_DEPTH, MAX_SYMBOL_NESTING_DEPTH, node_text};

pub(super) fn extract_imports(
    root: Node<'_>,
    src: &[u8],
    map: &mut BTreeMap<String, String>,
    all: &mut BTreeSet<String>,
    budget: &mut ImportBudget,
) {
    extract_rust_block_imports(root, src, map, all, budget, 0, true);
}

fn extract_rust_block_imports(
    parent: Node<'_>,
    src: &[u8],
    map: &mut BTreeMap<String, String>,
    all: &mut BTreeSet<String>,
    budget: &mut ImportBudget,
    depth: usize,
    descend_inline_mods: bool,
) {
    let mut cursor = parent.walk();
    for child in parent.children(&mut cursor) {
        if budget.is_exhausted() {
            break;
        }
        match child.kind() {
            "use_declaration" => {
                if let Some(arg) = child.child_by_field_name("argument") {
                    let mut sink = RustUseSink {
                        map,
                        extra_uses: None,
                        all,
                    };
                    collect_use_tree(arg, src, &mut sink, budget);
                }
            }
            "extern_crate_declaration" => {
                collect_extern_crate(child, src, map, all, budget);
            }
            "mod_item" if descend_inline_mods => {
                if let Some(body) = child.child_by_field_name("body") {
                    if depth >= MAX_SYMBOL_NESTING_DEPTH {
                        budget.mark_exhausted();
                        break;
                    }
                    // Record inline `mod` imports in file-level `all` without polluting root `map`.
                    let mut nested_map = BTreeMap::new();
                    extract_rust_block_imports(
                        body,
                        src,
                        &mut nested_map,
                        all,
                        budget,
                        depth + 1,
                        true,
                    );
                }
            }
            _ => {}
        }
    }
}

fn is_rust_non_exec_subtree(kind: &str) -> bool {
    matches!(
        kind,
        "line_comment"
            | "block_comment"
            | "string_literal"
            | "raw_string_literal"
            | "char_literal"
            | "byte_string_literal"
            | "raw_byte_string_literal"
            | "c_string_literal"
            | "raw_c_string_literal"
            | "byte_literal"
            | "integer_literal"
            | "float_literal"
            | "boolean_literal"
            | "attribute_item"
            | "inner_attribute_item"
            | "token_tree"
    )
}

/// Collects `use` and `extern crate` declarations inside Rust function/const/static/impl/trait/block
/// bodies for whole-file `(deps)` without affecting per-symbol root import budgets.
pub(crate) fn collect_rust_fn_body_imports(
    root: Node<'_>,
    src: &[u8],
    all: &mut BTreeSet<String>,
) -> bool {
    let mut discard = BTreeMap::new();
    let mut budget = ImportBudget::default();
    let mut stack = vec![(root, 0usize, false)];
    while let Some((node, depth, inside_body)) = stack.pop() {
        if budget.is_exhausted() {
            break;
        }
        if depth >= MAX_AST_DEPTH {
            budget.mark_exhausted();
            break;
        }
        match node.kind() {
            "use_declaration" => {
                if inside_body && let Some(arg) = node.child_by_field_name("argument") {
                    let mut sink = RustUseSink {
                        map: &mut discard,
                        extra_uses: None,
                        all,
                    };
                    collect_use_tree(arg, src, &mut sink, &mut budget);
                }
            }
            "extern_crate_declaration" => {
                if inside_body {
                    collect_extern_crate(node, src, &mut discard, all, &mut budget);
                }
            }
            kind if is_rust_non_exec_subtree(kind) => {}
            kind => {
                let next_inside =
                    inside_body || !matches!(kind, "source_file" | "mod_item" | "declaration_list");
                let start = stack.len();
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    if child.child_count() > 0 && !is_rust_non_exec_subtree(child.kind()) {
                        stack.push((child, depth + 1, next_inside));
                    }
                }
                stack[start..].reverse();
            }
        }
    }
    budget.is_exhausted()
}

/// Direct `use` and `extern crate` bindings declared inside a single Rust scope node.
pub(crate) struct RustScopeImports {
    pub(crate) map: BTreeMap<String, String>,
    pub(crate) extra_uses: BTreeMap<String, Vec<String>>,
    pub(crate) externs: BTreeMap<String, String>,
    pub(crate) all: BTreeSet<String>,
    pub(crate) exhausted: bool,
}

/// Extracts `use` and `extern crate` imports directly declared inside a Rust scope node,
/// without descending into nested modules or inner blocks.
pub(crate) fn extract_rust_scope_imports(scope_node: Node<'_>, src: &[u8]) -> RustScopeImports {
    let (mut map, mut extra_uses, mut externs, mut all, mut budget) = (
        BTreeMap::new(),
        BTreeMap::new(),
        BTreeMap::new(),
        BTreeSet::new(),
        ImportBudget::default(),
    );
    let mut cursor = scope_node.walk();
    for child in scope_node.children(&mut cursor) {
        if budget.is_exhausted() {
            break;
        }
        if child.kind() == "use_declaration"
            && let Some(arg) = child.child_by_field_name("argument")
        {
            let mut sink = RustUseSink {
                map: &mut map,
                extra_uses: Some(&mut extra_uses),
                all: &mut all,
            };
            collect_use_tree(arg, src, &mut sink, &mut budget);
        } else if child.kind() == "extern_crate_declaration" {
            collect_extern_crate(child, src, &mut externs, &mut all, &mut budget);
        }
    }
    RustScopeImports {
        map,
        extra_uses,
        externs,
        all,
        exhausted: budget.is_exhausted(),
    }
}

pub(crate) fn strip_rust_raw_ident(s: &str) -> &str {
    s.strip_prefix("r#").unwrap_or(s)
}

struct RustUseSink<'a> {
    map: &'a mut BTreeMap<String, String>,
    extra_uses: Option<&'a mut BTreeMap<String, Vec<String>>>,
    all: &'a mut BTreeSet<String>,
}

impl RustUseSink<'_> {
    fn insert_binding(&mut self, name: &str, canonical: String) {
        if let Some(extra) = self.extra_uses.as_deref_mut() {
            if let Some(first) = self.map.get(name) {
                if first != &canonical {
                    let list = extra.entry(name.to_owned()).or_default();
                    if !list.iter().any(|existing| existing == &canonical) {
                        list.push(canonical);
                    }
                }
            } else {
                self.map.insert(name.to_owned(), canonical);
            }
        } else {
            self.map.insert(name.to_owned(), canonical);
        }
    }

    fn try_insert_str(
        &mut self,
        budget: &mut ImportBudget,
        local: Option<&str>,
        canonical: &str,
    ) -> bool {
        if !budget.try_consume(ImportBudget::entry_bytes(local, canonical.len())) {
            return false;
        }
        if let Some(name) = local {
            self.insert_binding(name, canonical.to_owned());
        }
        self.all.insert(canonical.to_owned());
        true
    }

    fn try_insert_joined_with_sep(
        &mut self,
        budget: &mut ImportBudget,
        local: Option<&str>,
        prefix: &str,
        sep: &str,
        member: &str,
    ) -> bool {
        let canonical_len = prefix
            .len()
            .saturating_add(sep.len())
            .saturating_add(member.len());
        if !budget.try_consume(ImportBudget::entry_bytes(local, canonical_len)) {
            return false;
        }
        let mut canonical = String::with_capacity(canonical_len);
        canonical.push_str(prefix);
        canonical.push_str(sep);
        canonical.push_str(member);
        if let Some(name) = local {
            self.insert_binding(name, canonical.clone());
        }
        self.all.insert(canonical);
        true
    }
}

fn collect_extern_crate(
    decl: Node<'_>,
    src: &[u8],
    map: &mut BTreeMap<String, String>,
    all: &mut BTreeSet<String>,
    budget: &mut ImportBudget,
) {
    let Some(name_node) = decl.child_by_field_name("name") else {
        return;
    };
    let crate_name = strip_rust_raw_ident(node_text(name_node, src).trim());
    if crate_name.is_empty() {
        return;
    }
    let target = if crate_name == "self" {
        "crate"
    } else {
        crate_name
    };
    let local = match decl.child_by_field_name("alias") {
        Some(alias_node) => {
            let alias = strip_rust_raw_ident(node_text(alias_node, src).trim());
            (!alias.is_empty() && alias != "_").then_some(alias)
        }
        None => (crate_name != "self").then_some(crate_name),
    };
    let _ = budget.try_insert_str(map, all, local, target);
}

fn collect_use_tree(
    root: Node<'_>,
    src: &[u8],
    sink: &mut RustUseSink<'_>,
    budget: &mut ImportBudget,
) {
    let mut stack: Vec<(Node<'_>, Rc<str>, usize)> = vec![(root, Rc::from(""), 0)];
    while let Some((node, prefix, depth)) = stack.pop() {
        if budget.is_exhausted() {
            break;
        }
        match node.kind() {
            "scoped_use_list" => {
                if depth >= MAX_AST_DEPTH {
                    budget.mark_exhausted();
                    break;
                }
                let path = match node.child_by_field_name("path") {
                    Some(p) => format_rust_use_path(p, src, budget).unwrap_or_default(),
                    None if prefix.is_empty() && has_leading_double_colon(node) => {
                        Cow::Borrowed("::")
                    }
                    None => Cow::Borrowed(""),
                };
                let next_prefix: Rc<str> = if path.is_empty() {
                    if !budget.try_consume(0) {
                        break;
                    }
                    Rc::clone(&prefix)
                } else {
                    let next_len = joined_rust_path_len(&prefix, &path);
                    if !budget.try_consume(next_len) {
                        break;
                    }
                    Rc::from(join_rust_path(&prefix, &path))
                };
                if let Some(list) = node.child_by_field_name("list") {
                    push_use_list_children(list, &next_prefix, depth + 1, &mut stack);
                }
            }
            "use_list" => {
                if depth >= MAX_AST_DEPTH {
                    budget.mark_exhausted();
                    break;
                }
                if !budget.try_consume(0) {
                    break;
                }
                push_use_list_children(node, &prefix, depth + 1, &mut stack);
            }
            "use_as_clause" | "scoped_identifier" | "identifier" | "self" | "use_wildcard"
                if !collect_use_leaf(node, &prefix, src, sink, budget) =>
            {
                break;
            }
            _ => {}
        }
    }
}

fn collect_use_leaf(
    node: Node<'_>,
    prefix: &str,
    src: &[u8],
    sink: &mut RustUseSink<'_>,
    budget: &mut ImportBudget,
) -> bool {
    match node.kind() {
        "use_as_clause" => {
            let (Some(path_node), Some(alias_node)) = (
                node.child_by_field_name("path"),
                node.child_by_field_name("alias"),
            ) else {
                return true;
            };
            let Some(path) = format_rust_use_path(path_node, src, budget) else {
                return true;
            };
            let alias = strip_rust_raw_ident(node_text(alias_node, src).trim());
            let local = (alias != "_").then_some(alias);
            let norm = path
                .strip_suffix("::self")
                .filter(|s| !s.is_empty())
                .unwrap_or(&path);
            if norm == "self" {
                let target = if prefix.is_empty() || prefix == "::" {
                    "self"
                } else {
                    prefix
                };
                sink.try_insert_str(budget, local, target)
            } else {
                try_insert_rust_path(budget, sink, local, prefix, norm)
            }
        }
        "scoped_identifier" | "identifier" | "self" => {
            let Some(raw) = format_rust_use_path(node, src, budget) else {
                return true;
            };
            let norm = raw
                .strip_suffix("::self")
                .filter(|s| !s.is_empty())
                .unwrap_or(&raw);
            if norm == "self" {
                if prefix.is_empty() || prefix == "::" {
                    return true;
                }
                let local = prefix.rsplit("::").next().unwrap_or(prefix);
                sink.try_insert_str(budget, Some(local), prefix)
            } else {
                let tail = if norm.is_empty() { prefix } else { norm };
                let local = tail.rsplit("::").next().unwrap_or(tail);
                try_insert_rust_path(budget, sink, Some(local), prefix, norm)
            }
        }
        "use_wildcard" => {
            let seg = format_rust_use_wildcard(node, src, budget);
            try_insert_rust_path(budget, sink, None, prefix, &seg)
        }
        _ => true,
    }
}

fn try_insert_rust_path(
    budget: &mut ImportBudget,
    sink: &mut RustUseSink<'_>,
    local: Option<&str>,
    prefix: &str,
    seg: &str,
) -> bool {
    if prefix.is_empty() {
        sink.try_insert_str(budget, local, seg)
    } else if seg.is_empty() {
        sink.try_insert_str(budget, local, prefix)
    } else {
        let clean_seg = seg.strip_prefix("::").unwrap_or(seg);
        if prefix == "::" {
            sink.try_insert_joined_with_sep(budget, local, "::", "", clean_seg)
        } else {
            sink.try_insert_joined_with_sep(budget, local, prefix, "::", clean_seg)
        }
    }
}

fn push_use_list_children<'tree>(
    list: Node<'tree>,
    prefix: &Rc<str>,
    next_depth: usize,
    stack: &mut Vec<(Node<'tree>, Rc<str>, usize)>,
) {
    let start = stack.len();
    let mut cursor = list.walk();
    for sub in list.children(&mut cursor).filter(Node::is_named) {
        stack.push((sub, Rc::clone(prefix), next_depth));
    }
    stack[start..].reverse();
}

fn joined_rust_path_len(prefix: &str, seg: &str) -> usize {
    match (prefix, seg.strip_prefix("::").unwrap_or(seg)) {
        ("", _) => seg.len(),
        (_, "") => prefix.len(),
        ("::", s) => 2usize.saturating_add(s.len()),
        (p, s) => p.len().saturating_add(2).saturating_add(s.len()),
    }
}

fn join_rust_path(prefix: &str, seg: &str) -> String {
    match (prefix, seg.strip_prefix("::").unwrap_or(seg)) {
        ("", _) => seg.to_owned(),
        (_, "") => prefix.to_owned(),
        ("::", s) => format!("::{s}"),
        (p, s) => format!("{p}::{s}"),
    }
}

fn has_leading_double_colon(node: Node<'_>) -> bool {
    let mut cursor = node.walk();
    node.children(&mut cursor)
        .find(|c| !matches!(c.kind(), "line_comment" | "block_comment"))
        .is_some_and(|c| !c.is_named() && c.kind() == "::")
}

fn format_rust_use_path<'a>(
    mut node: Node<'_>,
    src: &'a [u8],
    budget: &mut ImportBudget,
) -> Option<Cow<'a, str>> {
    if matches!(
        node.kind(),
        "identifier" | "crate" | "self" | "super" | "metavariable"
    ) {
        let seg = strip_rust_raw_ident(node_text(node, src).trim());
        return (!seg.is_empty()).then_some(Cow::Borrowed(seg));
    }
    let mut rev: Vec<&'a str> = Vec::new();
    let mut depth = 0usize;
    let mut has_leading_colons = false;
    loop {
        if depth >= MAX_AST_DEPTH {
            budget.mark_exhausted();
            return None;
        }
        depth += 1;
        match node.kind() {
            "scoped_identifier" => {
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
            "identifier" | "crate" | "self" | "super" | "metavariable" => {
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
    rev.reverse();
    let joined = rev.join("::");
    if has_leading_colons {
        Some(Cow::Owned(format!("::{joined}")))
    } else {
        Some(Cow::Owned(joined))
    }
}

fn format_rust_use_wildcard(node: Node<'_>, src: &[u8], budget: &mut ImportBudget) -> String {
    let mut cursor = node.walk();
    let path_child = node
        .named_children(&mut cursor)
        .find(|c| !matches!(c.kind(), "line_comment" | "block_comment"));
    match path_child.and_then(|c| format_rust_use_path(c, src, budget)) {
        Some(prefix) if !prefix.is_empty() => format!("{prefix}::*"),
        _ if has_leading_double_colon(node) => "::*".to_owned(),
        _ => "*".to_owned(),
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/languages/rust_imports.rs"]
mod tests;
