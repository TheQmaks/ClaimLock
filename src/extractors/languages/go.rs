use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::Arc;

use tree_sitter::Node;

use super::go_literals::GoFileTypeIndex;
use super::{
    CachedSymbolIndex, CachedSymbolMatch, ImportBudget, MAX_AST_DEPTH, NodeLocator, SymbolScopeId,
    cache_nodes, contains_go_iota_with_cache, decode_go_string_literal, empty_locators, node_text,
    strip_quotes,
};

/// Unwraps nested Go `parenthesized_expression` / `parenthesized_type` wrappers up to `MAX_AST_DEPTH`.
pub(crate) fn unwrap_go_parenthesized(mut node: Node<'_>) -> Node<'_> {
    for _ in 0..MAX_AST_DEPTH {
        if !matches!(
            node.kind(),
            "parenthesized_type" | "parenthesized_expression"
        ) {
            break;
        }
        let mut cur = node.walk();
        let Some(inner) = node
            .named_children(&mut cur)
            .find(|c| c.kind() != "comment")
        else {
            break;
        };
        node = inner;
    }
    node
}

/// Unwraps nested Go generic call instantiations (`generic_function`, `index_list_expression`,
/// `index_expression`, `generic_type`, `type_instantiation_expression`) and enclosing parentheses
/// up to `MAX_AST_DEPTH`, rejecting non-type slice/map index dispatches.
pub(crate) fn unwrap_go_generic_callee(mut callee: Node<'_>) -> Option<Node<'_>> {
    for _ in 0..MAX_AST_DEPTH {
        callee = unwrap_go_parenthesized(callee);
        callee = match callee.kind() {
            "generic_function" => callee.child_by_field_name("function")?,
            "index_list_expression" => callee.child_by_field_name("operand")?,
            "generic_type" | "type_instantiation_expression" => {
                callee.child_by_field_name("type")?
            }
            "index_expression" => {
                let idx = callee.child_by_field_name("index")?;
                is_go_generic_type_arg_index(idx)
                    .then(|| callee.child_by_field_name("operand"))
                    .flatten()?
            }
            _ => return Some(callee),
        };
    }
    None
}

/// Returns `true` when `idx` (after unwrapping parenthesized wrappers up to `MAX_AST_DEPTH`) can
/// syntactically be a Go generic type argument rather than a slice/map index expression.
pub(crate) fn is_go_generic_type_arg_index(idx: Node<'_>) -> bool {
    let idx = unwrap_go_parenthesized(idx);
    if idx.kind() == "unary_expression" {
        return idx
            .child_by_field_name("operator")
            .is_some_and(|op| op.kind() == "*");
    }
    matches!(
        idx.kind(),
        "identifier"
            | "selector_expression"
            | "type_identifier"
            | "qualified_type"
            | "pointer_type"
            | "slice_type"
            | "array_type"
            | "map_type"
            | "channel_type"
            | "struct_type"
            | "interface_type"
            | "function_type"
            | "generic_type"
    )
}

/// Returns `true` iff `text` is a semantic Go compiler/cgo/build/line directive (`//go:...`,
/// `// +build ...` / `//+build ...`, `//export ...`, `//extern ...`, `//line ...`, or `/*line ...*/`).
pub(crate) fn is_go_compiler_directive(text: &str) -> bool {
    let is_plus_build = text
        .strip_prefix("//")
        .map(|rest| rest.trim_start_matches([' ', '\t']))
        .is_some_and(|rest| rest.starts_with("+build ") || rest.starts_with("+build\t"));
    text.starts_with("//go:")
        || is_plus_build
        || text.starts_with("//export ")
        || text.starts_with("//export\t")
        || text.starts_with("//extern ")
        || text.starts_with("//extern\t")
        || text.starts_with("//line ")
        || text.starts_with("//line\t")
        || text.starts_with("/*line ")
        || text.starts_with("/*line\t")
}

/// Collects AST node IDs of Go cgo preamble comments (`/* ... */` or `// ...` groups immediately
/// preceding a standalone `import "C"` with no intervening blank line), which `cmd/cgo` compiles
/// as C source and `#cgo` linker/compiler flags.
pub(crate) fn collect_go_cgo_preamble_comment_ids(root: Node<'_>, src: &[u8]) -> HashSet<usize> {
    let mut ids = HashSet::new();
    let mut cursor = root.walk();
    for child in root.children(&mut cursor) {
        if child.kind() != "import_declaration" || !is_standalone_cgo_import(child, src) {
            continue;
        }
        let mut next_start = child.start_byte();
        let mut prev = child.prev_sibling();
        while let Some(sib) = prev {
            if sib.kind() != "comment" {
                break;
            }
            if has_blank_line_between(src, sib.end_byte(), next_start) {
                break;
            }
            ids.insert(sib.id());
            next_start = sib.start_byte();
            prev = sib.prev_sibling();
        }
    }
    ids
}

fn is_standalone_cgo_import(import_decl: Node<'_>, src: &[u8]) -> bool {
    let mut spec_count = 0usize;
    let mut is_c = false;
    let mut cursor = import_decl.walk();
    for child in import_decl.children(&mut cursor) {
        if child.kind() == "import_spec_list" {
            return false;
        }
        if child.kind() == "import_spec" {
            spec_count += 1;
            if let Some(path_node) = child.child_by_field_name("path") {
                is_c = strip_quotes(node_text(path_node, src)) == "C";
            }
        }
    }
    spec_count == 1 && is_c
}

fn has_blank_line_between(src: &[u8], start: usize, end: usize) -> bool {
    let Some(gap) = src.get(start..end) else {
        return true;
    };
    let mut newlines = 0usize;
    for &b in gap {
        if b == b'\n' {
            newlines += 1;
            if newlines >= 2 {
                return true;
            }
        }
    }
    false
}

pub(super) fn index(root: Node<'_>, src: &[u8], index: &mut CachedSymbolIndex) {
    let iota_shadowed = go_file_shadows_iota(root, src);
    let go_type_cache = OnceCell::new();
    let mut cursor = root.walk();
    for child in root.children(&mut cursor) {
        match child.kind() {
            "function_declaration" => {
                if let Some(name) = child.child_by_field_name("name") {
                    index.push(
                        SymbolScopeId::ROOT,
                        node_text(name, src),
                        CachedSymbolMatch::with_prefix(
                            child,
                            &collect_preceding_go_directives(child, src),
                            None,
                        ),
                    );
                }
            }
            "method_declaration" => {
                if let (Some(recv), Some(name)) = (
                    child.child_by_field_name("receiver"),
                    child.child_by_field_name("name"),
                ) && let Some(recv_type) = extract_receiver_type(recv, src)
                {
                    let method_name = node_text(name, src);
                    if !method_name.is_empty() {
                        let recv_scope = index.enter(SymbolScopeId::ROOT, recv_type);
                        index.push(
                            recv_scope,
                            method_name,
                            CachedSymbolMatch::with_prefix(
                                child,
                                &collect_preceding_go_directives(child, src),
                                None,
                            ),
                        );
                    }
                }
            }
            "type_declaration" => {
                let decl_directives = if is_grouped_go_decl(child) {
                    empty_locators()
                } else {
                    cache_nodes(&collect_preceding_go_directives(child, src))
                };
                let mut tcur = child.walk();
                for spec in child.children(&mut tcur) {
                    if matches!(spec.kind(), "type_spec" | "type_alias")
                        && let Some(name) = spec.child_by_field_name("name")
                    {
                        let spec_directives = collect_preceding_go_directives(spec, src);
                        let directives =
                            combine_cached_directives(&decl_directives, &spec_directives);
                        let is_alias = spec.kind() == "type_alias";
                        index.push(
                            SymbolScopeId::ROOT,
                            node_text(name, src),
                            CachedSymbolMatch::with_cached_prefixes(
                                spec,
                                directives,
                                empty_locators(),
                                if is_alias {
                                    spec.child_by_field_name("type")
                                } else {
                                    None
                                },
                            ),
                        );
                    }
                }
            }
            "const_declaration" => {
                index_const_declaration(child, root, src, iota_shadowed, &go_type_cache, index);
            }
            "var_declaration" => {
                index_var_declaration(child, src, index);
            }
            _ => {}
        }
    }
}

fn combine_cached_directives(
    decl_directives: &Arc<[NodeLocator]>,
    spec_directives: &[Node<'_>],
) -> Arc<[NodeLocator]> {
    if spec_directives.is_empty() {
        return Arc::clone(decl_directives);
    }
    if decl_directives.is_empty() {
        return cache_nodes(spec_directives);
    }
    decl_directives
        .iter()
        .copied()
        .chain(spec_directives.iter().copied().map(NodeLocator::from_node))
        .collect()
}

fn is_grouped_go_decl(decl: Node<'_>) -> bool {
    let mut cur = decl.walk();
    decl.children(&mut cur).any(|c| {
        matches!(
            c.kind(),
            "(" | "const_spec_list" | "var_spec_list" | "type_spec_list"
        )
    })
}

/// Collects preceding Go compiler/cgo directives in source order. Per Go `embed` and compiler
/// rules, blank lines and `//` line comments may appear between a directive and its declaration,
/// whereas block comments (`/* ... */`), trailing inline comments, and other nodes terminate it.
fn collect_preceding_go_directives<'tree>(node: Node<'tree>, src: &[u8]) -> Vec<Node<'tree>> {
    let mut directives = Vec::new();
    let mut cursor = node.prev_sibling();
    while let Some(sib) = cursor {
        if sib.kind() != "comment" || !is_line_leading_node(sib, src) {
            break;
        }
        let text = node_text(sib, src);
        if !text.starts_with("//") {
            break;
        }
        if is_go_compiler_directive(text) {
            directives.push(sib);
        }
        cursor = sib.prev_sibling();
    }
    directives.reverse();
    directives
}

fn is_line_leading_node(node: Node<'_>, src: &[u8]) -> bool {
    let mut i = node.start_byte();
    while i > 0 {
        let b = src[i - 1];
        if b == b'\n' {
            return true;
        }
        if b == b' ' || b == b'\t' {
            i -= 1;
            continue;
        }
        return i == 3 && src.starts_with(b"\xEF\xBB\xBF");
    }
    true
}

fn extract_spec_names_and_values<'tree>(spec: Node<'tree>) -> (Vec<Node<'tree>>, Vec<Node<'tree>>) {
    let mut ncur = spec.walk();
    let names: Vec<Node<'tree>> = spec
        .children_by_field_name("name", &mut ncur)
        .filter(|n| n.kind() == "identifier")
        .collect();
    let values: Vec<Node<'tree>> = spec
        .child_by_field_name("value")
        .map_or_else(Vec::new, |v| {
            if v.kind() == "expression_list" {
                let mut vcur = v.walk();
                v.children(&mut vcur)
                    .filter(|c| c.is_named() && c.kind() != "comment")
                    .collect()
            } else {
                vec![v]
            }
        });
    (names, values)
}

/// Returns `true` when any file-block import or package-block declaration (`const`, `var`,
/// `type`, or top-level `func` — excluding methods) binds `iota`, shadowing predeclared `iota`
/// throughout the entire Go file per the Go language specification.
fn go_file_shadows_iota(root: Node<'_>, src: &[u8]) -> bool {
    let mut cursor = root.walk();
    for child in root.children(&mut cursor) {
        match child.kind() {
            "function_declaration" => {
                if child
                    .child_by_field_name("name")
                    .is_some_and(|n| node_text(n, src).trim() == "iota")
                {
                    return true;
                }
            }
            "import_declaration" if go_import_decl_binds_iota(child, src) => return true,
            "const_declaration" | "var_declaration" | "type_declaration"
                if go_decl_binds_iota(child, src) =>
            {
                return true;
            }
            _ => {}
        }
    }
    false
}

fn go_import_decl_binds_iota(decl: Node<'_>, src: &[u8]) -> bool {
    let mut stack = vec![decl];
    while let Some(node) = stack.pop() {
        if node.kind() == "import_spec" {
            if let Some(name_node) = node.child_by_field_name("name") {
                if node_text(name_node, src).trim() == "iota" {
                    return true;
                }
            } else if let Some(path_node) = node.child_by_field_name("path") {
                let pkg = decode_go_string_literal(node_text(path_node, src));
                if default_package_name(&pkg) == "iota" {
                    return true;
                }
            }
            continue;
        }
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            if matches!(child.kind(), "import_spec_list" | "import_spec") {
                stack.push(child);
            }
        }
    }
    false
}

fn go_decl_binds_iota(decl: Node<'_>, src: &[u8]) -> bool {
    let mut stack = vec![decl];
    while let Some(node) = stack.pop() {
        match node.kind() {
            "const_spec" | "var_spec" | "type_spec" | "type_alias" => {
                let mut ncur = node.walk();
                if node
                    .children_by_field_name("name", &mut ncur)
                    .any(|n| node_text(n, src).trim() == "iota")
                {
                    return true;
                }
            }
            "const_declaration" | "var_declaration" | "type_declaration" | "const_spec_list"
            | "var_spec_list" | "type_spec_list" => {
                let mut cursor = node.walk();
                for child in node.children(&mut cursor) {
                    if matches!(
                        child.kind(),
                        "const_spec"
                            | "var_spec"
                            | "type_spec"
                            | "type_alias"
                            | "const_spec_list"
                            | "var_spec_list"
                            | "type_spec_list"
                    ) {
                        stack.push(child);
                    }
                }
            }
            _ => {}
        }
    }
    false
}

/// Indexes a Go `const` declaration in source order, propagating inherited RHS expressions
/// and per-spec `iota` indices across implicit continuation lines per the Go spec.
fn index_const_declaration<'a>(
    root: Node<'a>,
    file_root: Node<'a>,
    src: &[u8],
    iota_shadowed: bool,
    go_type_cache: &OnceCell<GoFileTypeIndex>,
    index: &mut CachedSymbolIndex,
) {
    let mut specs = Vec::new();
    let mut worklist = vec![root];
    while let Some(parent) = worklist.pop() {
        let mut nested = Vec::new();
        let mut cursor = parent.walk();
        for child in parent.children(&mut cursor) {
            match child.kind() {
                "const_spec" => specs.push(child),
                "const_spec_list" => nested.push(child),
                _ => {}
            }
        }
        for list in nested.into_iter().rev() {
            worklist.push(list);
        }
    }

    let decl_directives = if is_grouped_go_decl(root) {
        empty_locators()
    } else {
        cache_nodes(&collect_preceding_go_directives(root, src))
    };
    let mut last_values: Vec<Node<'_>> = Vec::new();
    let mut last_value_has_iota: Vec<bool> = Vec::new();
    let mut last_type: Option<Node<'_>> = None;
    for (spec_idx, spec) in specs.into_iter().enumerate() {
        let spec_directives = collect_preceding_go_directives(spec, src);
        let shared_prefixes = combine_cached_directives(&decl_directives, &spec_directives);
        let (names, explicit_values) = extract_spec_names_and_values(spec);
        let explicit_type = spec.child_by_field_name("type");
        let inherited_type = if !explicit_values.is_empty() {
            last_type = explicit_type;
            last_value_has_iota.clear();
            if !iota_shadowed {
                last_value_has_iota.extend(
                    explicit_values
                        .iter()
                        .map(|&v| contains_go_iota_with_cache(v, file_root, src, go_type_cache)),
                );
            }
            last_values = explicit_values;
            None
        } else if explicit_type.is_none() {
            last_type
        } else {
            None
        };
        let paired = last_values.len() == names.len();
        for (idx, name) in names.into_iter().enumerate() {
            let val_node = if paired {
                last_values.get(idx).copied()
            } else {
                None
            };
            let go_iota_index = val_node.and_then(|_| {
                last_value_has_iota
                    .get(idx)
                    .copied()
                    .filter(|&has_iota| has_iota)
                    .map(|_| spec_idx)
            });
            let sym = CachedSymbolMatch::with_cached_prefixes(
                spec,
                Arc::clone(&shared_prefixes),
                empty_locators(),
                val_node,
            )
            .with_go_iota_index(go_iota_index)
            .with_go_type_node(inherited_type);
            index.push(SymbolScopeId::ROOT, node_text(name, src), sym);
        }
    }
}

fn index_var_declaration(root: Node<'_>, src: &[u8], index: &mut CachedSymbolIndex) {
    let decl_directives = if is_grouped_go_decl(root) {
        empty_locators()
    } else {
        cache_nodes(&collect_preceding_go_directives(root, src))
    };
    let mut worklist = vec![root];
    while let Some(parent) = worklist.pop() {
        let mut nested_lists = Vec::new();
        let mut scur = parent.walk();
        for spec in parent.children(&mut scur) {
            match spec.kind() {
                "var_spec" => {
                    let spec_directives = collect_preceding_go_directives(spec, src);
                    let shared_prefixes =
                        combine_cached_directives(&decl_directives, &spec_directives);
                    let (names, values) = extract_spec_names_and_values(spec);
                    let paired = values.len() == names.len();
                    for (idx, name) in names.into_iter().enumerate() {
                        let val_node = if paired {
                            values.get(idx).copied()
                        } else {
                            None
                        };
                        index.push(
                            SymbolScopeId::ROOT,
                            node_text(name, src),
                            CachedSymbolMatch::with_cached_prefixes(
                                spec,
                                Arc::clone(&shared_prefixes),
                                empty_locators(),
                                val_node,
                            ),
                        );
                    }
                }
                "var_spec_list" => {
                    nested_lists.push(spec);
                }
                _ => {}
            }
        }
        for list in nested_lists.into_iter().rev() {
            worklist.push(list);
        }
    }
}

fn extract_receiver_type<'a>(receiver: Node<'_>, src: &'a [u8]) -> Option<&'a str> {
    let mut stack = vec![receiver];
    while let Some(node) = stack.pop() {
        if node.kind() == "type_identifier" {
            return Some(node_text(node, src));
        }
        let start = stack.len();
        let mut cursor = node.walk();
        stack.extend(node.children(&mut cursor));
        stack[start..].reverse();
    }
    None
}

pub(super) fn extract_imports(
    root: Node<'_>,
    src: &[u8],
    map: &mut BTreeMap<String, String>,
    all: &mut BTreeSet<String>,
    budget: &mut ImportBudget,
) {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if budget.is_exhausted() {
            break;
        }
        if node.kind() == "import_spec" {
            if let Some(path_node) = node.child_by_field_name("path") {
                let pkg = decode_go_string_literal(node_text(path_node, src));
                let explicit_local = node
                    .child_by_field_name("name")
                    .map(|n| node_text(n, src).trim());
                let local = explicit_local.unwrap_or_else(|| default_package_name(&pkg));
                let local_opt =
                    (local != "_" && local != "." && !local.is_empty()).then_some(local);
                let _ = budget.try_insert_str(map, all, local_opt, &pkg);
            }
            continue;
        }
        let start = stack.len();
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            if matches!(
                child.kind(),
                "import_declaration" | "import_spec_list" | "import_spec"
            ) {
                stack.push(child);
            }
        }
        stack[start..].reverse();
    }
}

/// Collects Go dot-imported package paths (`import . "pkg/path"`) whose exported identifiers
/// enter file scope unqualified.
pub(crate) fn extract_go_dot_imports(root: Node<'_>, src: &[u8]) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node.kind() == "import_spec" {
            if node
                .child_by_field_name("name")
                .is_some_and(|n| node_text(n, src).trim() == ".")
                && let Some(path_node) = node.child_by_field_name("path")
            {
                let pkg = decode_go_string_literal(node_text(path_node, src));
                if !pkg.is_empty() && seen.insert(pkg.clone()) {
                    out.push(pkg);
                }
            }
            continue;
        }
        let start = stack.len();
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            if matches!(
                child.kind(),
                "import_declaration" | "import_spec_list" | "import_spec"
            ) {
                stack.push(child);
            }
        }
        stack[start..].reverse();
    }
    out
}

/// Derives Go's default imported package identifier from an import path:
/// strips trailing semantic major-version path segments (`/v2`..`/vN`, leaving `/v1` intact for
/// packages like `k8s.io/api/core/v1`) and `.vN` suffixes (e.g. `gopkg.in/yaml.v3` -> `yaml`).
fn default_package_name(import_path: &str) -> &str {
    let mut segments = import_path.rsplit('/');
    let Some(last) = segments.next() else {
        return import_path;
    };
    let candidate = if is_go_v2_plus_segment(last) {
        segments.next().unwrap_or(last)
    } else {
        last
    };
    if let Some((base, suffix)) = candidate.rsplit_once('.')
        && !base.is_empty()
        && is_dot_version_suffix(suffix)
    {
        return base;
    }
    candidate
}

fn is_go_v2_plus_segment(seg: &str) -> bool {
    let Some(digits) = seg.strip_prefix('v') else {
        return false;
    };
    !digits.is_empty()
        && !digits.starts_with('0')
        && digits.bytes().all(|b| b.is_ascii_digit())
        && digits.parse::<u64>().is_ok_and(|n| n >= 2)
}

fn is_dot_version_suffix(seg: &str) -> bool {
    let Some(digits) = seg.strip_prefix('v') else {
        return false;
    };
    !digits.is_empty()
        && (!digits.starts_with('0') || digits == "0")
        && digits.bytes().all(|b| b.is_ascii_digit())
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/languages/go.rs"]
mod tests;
