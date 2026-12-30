mod go;
mod go_literals;
mod go_scope;
mod go_strings;
mod go_type_index;
mod index;
mod java;
mod java_params;
mod js_ts;
mod js_ts_cjs;
mod js_ts_decorators;
mod js_ts_esm_imports;
mod js_ts_imports;
mod js_ts_members;
mod js_ts_rebind_walk;
mod js_ts_rebindings;
mod js_ts_scope;
mod js_ts_scope_shadow;
mod js_ts_strings;
mod js_ts_using;
mod python;
mod python_bindings;
mod python_class_headers;
mod python_class_scope;
mod python_imports;
mod python_rebindings;
mod python_rebindings_clauses;
mod python_scope;
mod rust;
mod rust_imports;

pub(crate) use go::{
    collect_go_cgo_preamble_comment_ids, extract_go_dot_imports, is_go_compiler_directive,
    unwrap_go_generic_callee, unwrap_go_parenthesized,
};
pub(crate) use go_literals::{GoFileTypeIndex, is_go_struct_composite_literal_field_key};
pub(crate) use go_scope::{
    GoIotaShadowTracker, collect_go_expr_list_ident_names, collect_go_fn_body_param_names,
    collect_go_prior_scope_bindings, collect_go_spec_names, collect_go_type_param_names,
    collect_go_type_switch_alias, contains_go_iota_with_cache, go_scope_has_local_bindings,
    is_go_lexical_scope_node, is_go_predeclared_iota_ref, is_go_short_decl_clause,
};
pub(crate) use go_strings::decode_go_string_literal;
pub(crate) use index::{
    CachedSymbolIndex, CachedSymbolMatch, NodeLocator, SymbolMatch, locators_have_error,
};
use index::{SymbolScopeId, cache_nodes, empty_locators};
pub(crate) use java_params::{
    count_java_array_dimensions, format_formal_parameters, is_java_type_trivia,
    java_callable_params_node, normalize_java_overload_selector,
    normalize_java_overload_selector_qualified,
};
pub(crate) use js_ts_decorators::{
    JsFnHeaderItem, collect_js_fn_header_parts, is_ts_nested_type_root_with_ancestors,
    is_ts_type_export_specifier_ref_with_ancestors, is_ts_type_query_root_with_ancestors,
};
pub(crate) use js_ts_scope::{
    collect_js_fn_param_names, collect_js_type_param_names, extract_js_scope_bindings_with_parent,
    js_root_shadows_require,
};
pub(crate) use js_ts_strings::decode_js_string_literal;
pub(crate) use js_ts_using::{
    JsDeclRhsRequire, classify_js_decl_rhs_dynamic_import_with_ancestors,
    classify_js_decl_rhs_require_with_ancestors, extract_cjs_require_target,
    extract_js_dynamic_import_rhs_target, extract_js_static_dynamic_import_arg,
    extract_js_static_require_arg, extract_ts_import_dep_target_with_ancestors,
    has_js_lexical_for_kind, is_js_var_for_in,
};
pub(crate) use python_bindings::{
    collect_python_as_pattern_names_at, collect_python_case_pattern_names_at,
    collect_python_comp_target_names, collect_python_ident_children,
    collect_python_lambda_walrus_names, collect_python_param_names, collect_python_target_names_at,
    collect_python_type_param_names, extract_python_type_alias_name,
};
pub(crate) use python_class_scope::{
    PyClassNameAction, PyClassTimeline, apply_python_import_map_to_frame,
    build_python_class_timeline,
};
pub(crate) use python_imports::{
    extract_python_imports_checked, extract_python_root_wildcards, extract_python_single_import,
};
pub(crate) use python_scope::extract_python_scope_bindings;
pub(crate) use rust::{RustFallbackMatches, lookup_rust_fallback_matches};
pub(crate) use rust_imports::{
    collect_rust_fn_body_imports, extract_rust_scope_imports, strip_rust_raw_ident,
};

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

use tree_sitter::{Language, Node, Parser, Tree};

use crate::errors::ClaimLockError;

pub(super) const MAX_SYMBOL_NESTING_DEPTH: usize = 32;
pub(crate) const MAX_AST_DEPTH: usize = 256;
pub(super) const MAX_IMPORT_EXPANSIONS: usize = 4_096;
pub(super) const MAX_IMPORT_BYTES: usize = 512 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum LanguageId {
    Python,
    TypeScript,
    Tsx,
    JavaScript,
    Go,
    Rust,
    Java,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct LanguageSpec {
    pub(crate) id: LanguageId,
    pub(crate) comment_kinds: &'static [&'static str],
    pub(crate) optional_semicolons: bool,
    pub(crate) has_python_docstrings: bool,
}

#[derive(Default)]
pub(super) struct ImportBudget {
    expansions: usize,
    bytes: usize,
    exhausted: bool,
}

impl ImportBudget {
    pub(super) const fn is_exhausted(&self) -> bool {
        self.exhausted
    }

    pub(super) fn mark_exhausted(&mut self) {
        self.exhausted = true;
    }

    pub(super) const fn entry_bytes(local: Option<&str>, canonical_len: usize) -> usize {
        match local {
            Some(name) => canonical_len
                .saturating_add(name.len())
                .saturating_add(canonical_len),
            None => canonical_len,
        }
    }

    pub(super) fn try_consume(&mut self, added_bytes: usize) -> bool {
        let Some(next_expansions) = self.expansions.checked_add(1) else {
            self.exhausted = true;
            return false;
        };
        let Some(next_bytes) = self.bytes.checked_add(added_bytes) else {
            self.exhausted = true;
            return false;
        };
        if next_expansions > MAX_IMPORT_EXPANSIONS || next_bytes > MAX_IMPORT_BYTES {
            self.exhausted = true;
            return false;
        }
        (self.expansions, self.bytes) = (next_expansions, next_bytes);
        true
    }

    pub(super) fn try_insert_str(
        &mut self,
        map: &mut BTreeMap<String, String>,
        all: &mut BTreeSet<String>,
        local: Option<&str>,
        canonical: &str,
    ) -> bool {
        if !self.try_consume(Self::entry_bytes(local, canonical.len())) {
            return false;
        }
        if let Some(name) = local {
            map.insert(name.to_owned(), canonical.to_owned());
        }
        all.insert(canonical.to_owned());
        true
    }

    pub(super) fn try_insert_joined(
        &mut self,
        map: &mut BTreeMap<String, String>,
        all: &mut BTreeSet<String>,
        local: Option<&str>,
        module: &str,
        member: &str,
    ) -> bool {
        self.try_insert_joined_with_sep(map, all, local, module, ".", member)
    }

    pub(super) fn try_insert_joined_with_sep(
        &mut self,
        map: &mut BTreeMap<String, String>,
        all: &mut BTreeSet<String>,
        local: Option<&str>,
        prefix: &str,
        sep: &str,
        member: &str,
    ) -> bool {
        let canonical_len = prefix
            .len()
            .saturating_add(sep.len())
            .saturating_add(member.len());
        if !self.try_consume(Self::entry_bytes(local, canonical_len)) {
            return false;
        }
        let mut canonical = String::with_capacity(canonical_len);
        canonical.push_str(prefix);
        canonical.push_str(sep);
        canonical.push_str(member);
        if let Some(name) = local {
            map.insert(name.to_owned(), canonical.clone());
        }
        all.insert(canonical);
        true
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CommentNode {
    pub(crate) start_line: usize,
    pub(crate) end_line: usize,
    pub(crate) start_col: usize,
    pub(crate) text: String,
}

pub(crate) fn language_for_path(rel_path: &str) -> Option<LanguageId> {
    let ext = Path::new(rel_path).extension()?.to_str()?;
    match ext.to_ascii_lowercase().as_str() {
        "py" => Some(LanguageId::Python),
        "ts" => Some(LanguageId::TypeScript),
        "tsx" => Some(LanguageId::Tsx),
        "js" | "jsx" | "mjs" | "cjs" => Some(LanguageId::JavaScript),
        "go" => Some(LanguageId::Go),
        "rs" => Some(LanguageId::Rust),
        "java" => Some(LanguageId::Java),
        _ => None,
    }
}

fn ts_language(id: LanguageId) -> Language {
    match id {
        LanguageId::Python => tree_sitter_python::LANGUAGE.into(),
        LanguageId::TypeScript => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
        LanguageId::Tsx => tree_sitter_typescript::LANGUAGE_TSX.into(),
        LanguageId::JavaScript => tree_sitter_javascript::LANGUAGE.into(),
        LanguageId::Go => tree_sitter_go::LANGUAGE.into(),
        LanguageId::Rust => tree_sitter_rust::LANGUAGE.into(),
        LanguageId::Java => tree_sitter_java::LANGUAGE.into(),
    }
}

pub(crate) const fn get_language_spec(id: LanguageId) -> LanguageSpec {
    let (comment_kinds, optional_semicolons, has_python_docstrings): (&[&str], bool, bool) =
        match id {
            LanguageId::Python => (&["comment"], false, true),
            LanguageId::TypeScript | LanguageId::Tsx | LanguageId::JavaScript => {
                (&["comment"], true, false)
            }
            LanguageId::Go => (&["comment"], false, false),
            LanguageId::Rust | LanguageId::Java => {
                (&["line_comment", "block_comment"], false, false)
            }
        };
    LanguageSpec {
        id,
        comment_kinds,
        optional_semicolons,
        has_python_docstrings,
    }
}

thread_local! {
    static THREAD_PARSERS: RefCell<HashMap<LanguageId, Parser>> = RefCell::new(HashMap::new());
}

pub(crate) fn parse_source(id: LanguageId, source: &str) -> Result<Tree, ClaimLockError> {
    THREAD_PARSERS.with(|cell| {
        let mut parsers = cell.borrow_mut();
        let parser = match parsers.entry(id) {
            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::hash_map::Entry::Vacant(entry) => {
                let mut parser = Parser::new();
                parser.set_language(&ts_language(id)).map_err(|err| {
                    ClaimLockError::broken_target(
                        format!("{id:?}"),
                        format!("failed to load tree-sitter grammar: {err}"),
                    )
                })?;
                entry.insert(parser)
            }
        };
        parser.reset();
        parser.parse(source, None).ok_or_else(|| {
            ClaimLockError::broken_target(format!("{id:?}"), "tree-sitter returned no syntax tree")
        })
    })
}

/// Returns every AST comment node in source order using a zero-allocation `TreeCursor` DFS.
pub(crate) fn extract_comment_nodes(id: LanguageId, source: &str) -> Vec<CommentNode> {
    let Ok(tree) = parse_source(id, source) else {
        return Vec::new();
    };
    let spec = get_language_spec(id);
    let src = source.as_bytes();
    let (mut out, mut cursor) = (Vec::new(), tree.walk());

    loop {
        let node = cursor.node();
        if spec.comment_kinds.contains(&node.kind()) {
            if let Ok(raw_text) = node.utf8_text(src) {
                let (start, end) = (node.start_position(), node.end_position());
                // tree-sitter-rust includes the trailing newline in `///` and `//!` doc-comment nodes.
                let (text, stripped_newline) = match raw_text.strip_suffix('\n') {
                    Some(no_lf) => (no_lf.strip_suffix('\r').unwrap_or(no_lf), true),
                    None => (raw_text, false),
                };
                let end_row = if stripped_newline && end.column == 0 && end.row > start.row {
                    end.row - 1
                } else {
                    end.row
                };
                out.push(CommentNode {
                    start_line: start.row + 1,
                    end_line: end_row + 1,
                    start_col: start.column,
                    text: text.to_owned(),
                });
            }
        } else if cursor.goto_first_child() {
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                return out;
            }
        }
    }
}

pub(crate) fn node_text<'a>(node: Node<'_>, src: &'a [u8]) -> &'a str {
    node.utf8_text(src).unwrap_or("")
}

/// Collects all top-level and member symbols directly into the hierarchical symbol trie
/// (`Symbol`, `Parent.Member`, Rust `Type::Trait.member`). Duplicate selector paths store
/// multiple matches for `AMBIGUOUS_TARGET`.
pub(super) fn build_cached_symbol_index(
    id: LanguageId,
    root: Node<'_>,
    src: &[u8],
) -> CachedSymbolIndex {
    let mut index = CachedSymbolIndex::new();
    match id {
        LanguageId::Python => python::index(root, src, &mut index),
        LanguageId::TypeScript | LanguageId::Tsx | LanguageId::JavaScript => {
            js_ts::index(root, src, SymbolScopeId::ROOT, &mut index);
        }
        LanguageId::Go => go::index(root, src, &mut index),
        LanguageId::Rust => rust::index(root, src, &mut index),
        LanguageId::Java => java::index(root, src, &mut index),
    }
    index
}

pub(crate) struct JsTsExtractedImports {
    pub(crate) map: BTreeMap<String, String>,
    pub(crate) multi_map: BTreeMap<String, Vec<String>>,
    pub(crate) type_map: BTreeMap<String, String>,
    pub(crate) type_shadowed: std::collections::HashSet<String>,
    pub(crate) value_shadowed: std::collections::HashSet<String>,
    pub(crate) all: BTreeSet<String>,
    pub(crate) exhausted: bool,
}

/// Extracts JS/TS value imports, type-only imports, root type shadows, and all dependencies
/// under `ImportBudget` without conflating TS value and type namespaces.
pub(crate) fn extract_js_ts_imports_checked(root: Node<'_>, src: &[u8]) -> JsTsExtractedImports {
    js_ts_imports::extract_js_ts_imports_checked(root, src)
}

/// Removes `name` and any dotted child keys (`"{name}.*"`) from a Python import map.
pub(crate) fn remove_import_and_dotted_children(
    map: &mut BTreeMap<String, String>,
    name: &str,
) -> bool {
    if name.is_empty() || map.is_empty() {
        return false;
    }
    let mut removed = map.remove(name).is_some();
    let mut start = String::with_capacity(name.len() + 1);
    start.push_str(name);
    start.push('.');
    let mut end = String::with_capacity(name.len() + 1);
    end.push_str(name);
    end.push('/');
    let keys: Vec<String> = map.range(start..end).map(|(k, _)| k.clone()).collect();
    for k in keys {
        map.remove(&k);
        removed = true;
    }
    removed
}

/// Extracts `(local_binding -> canonical_import_name)`, all canonical file-level imports, and
/// whether import extraction hit its expansion/byte/depth ceiling (caller must fail closed).
pub(crate) fn extract_imports_checked(
    id: LanguageId,
    root: Node<'_>,
    src: &[u8],
) -> (BTreeMap<String, String>, BTreeSet<String>, bool) {
    let (mut map, mut all_imports, mut budget) =
        (BTreeMap::new(), BTreeSet::new(), ImportBudget::default());
    let (m, a, b) = (&mut map, &mut all_imports, &mut budget);
    match id {
        LanguageId::Python => python_imports::extract_imports(root, src, m, a, b),
        LanguageId::TypeScript | LanguageId::Tsx | LanguageId::JavaScript => {
            js_ts_imports::extract_imports(root, src, m, a, b);
        }
        LanguageId::Go => go::extract_imports(root, src, m, a, b),
        LanguageId::Rust => rust_imports::extract_imports(root, src, m, a, b),
        LanguageId::Java => java::extract_imports(root, src, m, a, b),
    }
    (map, all_imports, budget.is_exhausted())
}

#[cfg(test)]
pub(crate) fn extract_imports(
    id: LanguageId,
    root: Node<'_>,
    src: &[u8],
) -> (BTreeMap<String, String>, BTreeSet<String>) {
    let (map, all, _) = extract_imports_checked(id, root, src);
    (map, all)
}

pub(crate) fn strip_quotes(raw: &str) -> String {
    let t = raw.trim();
    if let Some(first) = t.as_bytes().first()
        && matches!(first, b'"' | b'\'' | b'`')
        && t.len() >= 2
        && t.as_bytes().last() == Some(first)
    {
        t[1..t.len() - 1].to_owned()
    } else {
        t.to_owned()
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/languages/mod.rs"]
mod tests;
