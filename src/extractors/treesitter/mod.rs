mod cache;
mod callees;
mod dep_filter;
mod dep_positions;
mod deps;
mod deps_budget;
mod import_guard;
mod import_lookup;
mod java_abrupt;
mod java_breaks;
mod java_calls;
mod java_enclosing;
mod java_overload_env;
mod java_overloads;
mod java_pattern_cache;
mod java_patterns;
mod java_scope;
mod java_wildcards;
mod local_scopes;
mod local_scopes_js;
mod local_scopes_js_multi;
mod local_scopes_py;
mod local_scopes_py_class;
mod local_scopes_py_class_stmts;
mod member_lookup;
mod noise;
mod normalize;
mod normalize_delim;
mod normalize_helpers;
mod py_cond_emit;
mod py_signature;
mod rust_attrs;
mod rust_items;
mod rust_local_shadows;
mod rust_resolve;
mod rust_resolve_helpers;
mod rust_resolve_targets;
mod rust_scopes;
mod rust_token_shapes;
mod rust_tokens;
mod rust_use_select;
mod scope_caches;
mod snapshot;

use tree_sitter::Node;

use crate::errors::{ClaimLockError, MAX_AMBIGUOUS_LINE_SAMPLES, format_ambiguous_lines};
use crate::extractors::languages::{
    CachedSymbolMatch, LanguageId, RustFallbackMatches, SymbolMatch, collect_rust_fn_body_imports,
    is_go_compiler_directive, locators_have_error, lookup_rust_fallback_matches,
    normalize_java_overload_selector, normalize_java_overload_selector_qualified,
};
use crate::extractors::{make_evidence, make_evidence_self};
use crate::models::{CompactEvidence, EvidenceResult, IssueKind, SliceKind};

pub(crate) use self::cache::ParsedSource;
use self::cache::{AstVisitCharger, ExtractionBudget, SubtreeNormKey, TreeMemoKey};
pub(crate) use self::dep_filter::{DepFilterStrip, strip_dep_filter_base};
use self::dep_filter::{
    extract_filtered_deps, extract_filtered_deps_compact, split_dep_filter_selector,
};
use self::deps::extract_symbol_deps;
use self::java_overloads::{JavaOverloadMatcher, split_java_overload_params};
use self::member_lookup::resolve_lazy_member_candidates;
use self::normalize::{
    normalize_cst_budgeted, normalize_symbol_cst_cached, normalize_value_cst_cached,
};
use self::py_signature::resolve_python_param_candidates;
use self::snapshot::{
    extract_comment_stripped_text_budgeted, extract_readable_body_cached,
    extract_readable_signature_cached,
};

pub(crate) fn extract_from_tree_cached(
    parsed: &ParsedSource,
    selector: Option<&str>,
    slice_kind: SliceKind,
    target_label: &str,
) -> Result<EvidenceResult, ClaimLockError> {
    match selector {
        None => extract_whole_file(parsed, slice_kind, target_label),
        Some(sel) => {
            let (base_sel, dep_filter) = split_dep_filter_selector(sel, target_label)?;
            if let Some(filter) = dep_filter {
                return extract_filtered_deps(parsed, base_sel, &filter, slice_kind, target_label);
            }
            extract_symbol(parsed, sel, slice_kind, target_label)
        }
    }
}

pub(crate) fn extract_compact_from_tree_cached(
    parsed: &ParsedSource,
    selector: Option<&str>,
    slice_kind: SliceKind,
    target_label: &str,
) -> Result<CompactEvidence, ClaimLockError> {
    match selector {
        None => {
            if slice_kind == SliceKind::Exists {
                return extract_whole_file(parsed, slice_kind, target_label)
                    .map(CompactEvidence::from);
            }
            let key = TreeMemoKey::WholeFile(slice_kind);
            if let Some(hit) = parsed.get_memo(&key) {
                return Ok(hit);
            }
            let compact =
                CompactEvidence::from(extract_whole_file(parsed, slice_kind, target_label)?);
            parsed.insert_memo(key, compact.clone());
            Ok(compact)
        }
        Some(sel) => {
            let (base_sel, dep_filter) = split_dep_filter_selector(sel, target_label)?;
            if let Some(filter) = dep_filter {
                return extract_filtered_deps_compact(
                    parsed,
                    base_sel,
                    &filter,
                    slice_kind,
                    target_label,
                );
            }
            let sym = match resolve_symbol_matches(parsed, sel, slice_kind, target_label)? {
                SymbolLookup::Exists => {
                    return Ok(CompactEvidence::from(make_evidence(
                        "exists".to_owned(),
                        None,
                    )));
                }
                SymbolLookup::Unique(sym) => sym,
            };
            let key = TreeMemoKey::for_symbol(parsed.lang_id(), &sym, slice_kind);
            if let Some(ref memo_key) = key
                && let Some(hit) = parsed.get_memo(memo_key)
            {
                return Ok(hit);
            }
            let compact = CompactEvidence::from(extract_resolved_symbol(
                parsed,
                &sym,
                sel,
                slice_kind,
                target_label,
            )?);
            if let Some(memo_key) = key {
                parsed.insert_memo(memo_key, compact.clone());
            }
            Ok(compact)
        }
    }
}

pub(super) fn extract_whole_file(
    parsed: &ParsedSource,
    slice_kind: SliceKind,
    target_label: &str,
) -> Result<EvidenceResult, ClaimLockError> {
    let root = parsed.root_node();
    let check_syntax = || {
        if root.has_error() {
            Err(ClaimLockError::broken_target(
                target_label,
                "syntax error in target source file",
            ))
        } else {
            Ok(())
        }
    };

    match slice_kind {
        SliceKind::Signature | SliceKind::Value => Err(ClaimLockError::unsupported_slice(
            target_label,
            format!("slice '{slice_kind}' requires a #selector on source code files"),
        )),
        SliceKind::Exists => {
            check_syntax()?;
            Ok(make_evidence("exists".to_owned(), None))
        }
        SliceKind::Deps => {
            check_syntax()?;
            let imports = parsed.imports();
            if imports.exhausted {
                return Err(ClaimLockError::broken_target(
                    target_label,
                    "target file imports exceed extraction budget",
                ));
            }
            let mut all_imports_owned;
            let all_imports = if parsed.lang_id() == LanguageId::Rust {
                all_imports_owned = imports.all.clone();
                if collect_rust_fn_body_imports(root, parsed.source_bytes(), &mut all_imports_owned)
                {
                    return Err(ClaimLockError::broken_target(
                        target_label,
                        "target file imports exceed extraction budget",
                    ));
                }
                &all_imports_owned
            } else {
                &imports.all
            };
            let total_len: usize = all_imports
                .iter()
                .map(|imp| "import:".len().saturating_add(imp.len()).saturating_add(1))
                .sum();
            let mut canonical = String::with_capacity(total_len.saturating_sub(1));
            for (idx, imp) in all_imports.iter().enumerate() {
                if idx > 0 {
                    canonical.push('\n');
                }
                canonical.push_str("import:");
                canonical.push_str(imp);
            }
            Ok(make_evidence_self(canonical))
        }
        SliceKind::Body => {
            check_syntax()?;
            let mut budget = ExtractionBudget::for_node(root);
            let canonical = normalize_cst_budgeted(parsed, root, target_label, &mut budget)?;
            let snapshot =
                extract_comment_stripped_text_budgeted(parsed, root, target_label, &mut budget)?;
            Ok(make_evidence(canonical, Some(snapshot)))
        }
    }
}

pub(super) enum SymbolLookup<'tree> {
    Unique(Box<SymbolMatch<'tree>>),
    Exists,
}

fn cached_symbol_has_syntax_error(
    parsed: &ParsedSource,
    m: &CachedSymbolMatch,
    primary: Node<'_>,
    is_indexed: bool,
) -> bool {
    let root = parsed.root_node();
    if !root.has_error() {
        return false;
    }
    let prefixes_have_error = if is_indexed {
        parsed.prefix_slice_has_error(m.outer_prefix_slice_key(), m.outer_prefix_locators())
            || parsed.prefix_slice_has_error(m.prefix_slice_key(), m.prefix_locators())
    } else {
        locators_have_error(root, m.outer_prefix_locators())
            || locators_have_error(root, m.prefix_locators())
    };
    primary.has_error()
        || m.go_type_locator()
            .and_then(|loc| loc.resolve(root))
            .is_some_and(|n| n.has_error())
        || m.value_locator()
            .and_then(|loc| loc.resolve(root))
            .is_some_and(|n| n.has_error())
        || m.ts_enum_base_locator()
            .and_then(|loc| loc.resolve(root))
            .is_some_and(|n| n.has_error())
        || prefixes_have_error
        || locators_have_error(root, m.inline_prefix_locators())
}

fn insert_smallest_line(samples: &mut Vec<usize>, line: usize, cap: usize) {
    if samples.len() < cap {
        let pos = samples.partition_point(|&existing| existing <= line);
        samples.insert(pos, line);
    } else if samples.last().is_some_and(|&max_line| line < max_line) {
        let pos = samples.partition_point(|&existing| existing <= line);
        samples.pop();
        samples.insert(pos, line);
    }
}

enum SymbolCandidates<'tree> {
    Borrowed(&'tree [CachedSymbolMatch]),
    Owned(Vec<CachedSymbolMatch>),
}

impl SymbolCandidates<'_> {
    fn as_slice(&self) -> &[CachedSymbolMatch] {
        match self {
            Self::Borrowed(s) => s,
            Self::Owned(v) => v.as_slice(),
        }
    }
}

fn lookup_symbol_candidates<'tree>(
    parsed: &'tree ParsedSource,
    selector: &str,
    slice_kind: SliceKind,
    target_label: &str,
) -> Result<(SymbolCandidates<'tree>, Option<String>), ClaimLockError> {
    let index = parsed.symbol_index();
    let mut java_qualified_filter: Option<String> = None;
    let cached_matches = if parsed.lang_id() == LanguageId::Java && selector.contains('(') {
        let qual = normalize_java_overload_selector_qualified(selector);
        let simple = normalize_java_overload_selector(selector);
        match (qual.as_deref(), simple.as_deref()) {
            (Some(q), Some(s)) if q == s => index.get(selector).or_else(|| index.get(s)),
            (Some(q), Some(s)) => {
                if parsed.has_import_parse_error() {
                    return Err(ClaimLockError::broken_target(
                        target_label,
                        "syntax error in target file imports prevents accurate overload resolution",
                    ));
                }
                if parsed.imports().exhausted {
                    return Err(ClaimLockError::broken_target(
                        target_label,
                        "target file imports exceed extraction budget for overload resolution",
                    ));
                }
                java_qualified_filter = split_java_overload_params(q).map(str::to_owned);
                index.get(s)
            }
            _ => index.get(selector),
        }
    } else {
        index.get(selector)
    };
    if let Some(matches) = cached_matches {
        return Ok((SymbolCandidates::Borrowed(matches), java_qualified_filter));
    }
    if parsed.lang_id() == LanguageId::Rust
        && let Some(rust_matches) =
            lookup_rust_fallback_matches(index, selector, slice_kind, target_label)?
    {
        let candidates = match rust_matches {
            RustFallbackMatches::Borrowed(borrowed) => SymbolCandidates::Borrowed(borrowed),
            RustFallbackMatches::Owned(owned) => SymbolCandidates::Owned(owned),
        };
        return Ok((candidates, None));
    }
    if parsed.lang_id() == LanguageId::Python
        && let Some((parent_sel, param_name)) = selector.rsplit_once('.')
        && let Some(parent_matches) = index.get(parent_sel)
    {
        let param_matches = resolve_python_param_candidates(
            parent_matches,
            parsed.root_node(),
            parsed.source_bytes(),
            param_name,
        );
        if !param_matches.is_empty() {
            return Ok((SymbolCandidates::Owned(param_matches), None));
        }
    }
    let lazy_matches = resolve_lazy_member_candidates(parsed, index, selector);
    if !lazy_matches.is_empty() {
        return Ok((SymbolCandidates::Owned(lazy_matches), None));
    }
    let detail = if parsed.root_node().has_error() {
        format!("symbol '{selector}' not found (target file contains syntax errors)")
    } else {
        format!("symbol '{selector}' not found")
    };
    Err(ClaimLockError::broken_target(target_label, detail))
}

pub(super) fn resolve_symbol_matches<'tree>(
    parsed: &'tree ParsedSource,
    selector: &str,
    slice_kind: SliceKind,
    target_label: &str,
) -> Result<SymbolLookup<'tree>, ClaimLockError> {
    let root = parsed.root_node();
    let (cached_matches, java_qualified_filter) =
        lookup_symbol_candidates(parsed, selector, slice_kind, target_label)?;
    let is_indexed = matches!(cached_matches, SymbolCandidates::Borrowed(_));

    let mut first_match: Option<(&CachedSymbolMatch, Node<'tree>)> = None;
    let mut match_count = 0usize;
    let mut sample_lines: Vec<usize> = Vec::new();
    let mut overload_matcher =
        JavaOverloadMatcher::new(parsed, java_qualified_filter.as_deref(), target_label)?;
    for m in cached_matches.as_slice() {
        overload_matcher.charge(1, target_label)?;
        let Some(primary) = m.resolve_primary(root) else {
            continue;
        };
        if !overload_matcher.matches(parsed, primary, target_label)? {
            continue;
        }
        match_count += 1;
        if slice_kind == SliceKind::Exists
            && cached_symbol_has_syntax_error(parsed, m, primary, is_indexed)
        {
            return Err(ClaimLockError::broken_target(
                target_label,
                format!("syntax error inside target symbol '{selector}'"),
            ));
        }
        if slice_kind != SliceKind::Exists {
            insert_smallest_line(
                &mut sample_lines,
                primary.start_position().row + 1,
                MAX_AMBIGUOUS_LINE_SAMPLES,
            );
        }
        if first_match.is_none() {
            first_match = Some((m, primary));
        }
    }
    let Some((winner, primary)) = first_match else {
        return Err(ClaimLockError::broken_target(
            target_label,
            format!("symbol '{selector}' not found"),
        ));
    };

    if match_count > 1 {
        if slice_kind == SliceKind::Exists {
            return Ok(SymbolLookup::Exists);
        }
        let line_list = format_ambiguous_lines(&sample_lines, match_count);
        return Err(ClaimLockError::target_resolution(
            IssueKind::AmbiguousTarget,
            target_label,
            format!("symbol '{selector}' matched {match_count} definitions at lines {line_list}"),
        ));
    }

    if slice_kind == SliceKind::Exists {
        return Ok(SymbolLookup::Exists);
    }
    if cached_symbol_has_syntax_error(parsed, winner, primary, is_indexed) {
        return Err(ClaimLockError::broken_target(
            target_label,
            format!("syntax error inside target symbol '{selector}'"),
        ));
    }
    if is_indexed {
        parsed.check_cached_shared_subtree_fanout(winner, slice_kind, target_label)?;
    }
    let resolved = if slice_kind == SliceKind::Value {
        winner.resolve_without_prefixes(root)
    } else {
        winner.resolve(root)
    };
    let Some(sym) = resolved else {
        return Err(ClaimLockError::broken_target(
            target_label,
            format!("symbol '{selector}' not found"),
        ));
    };
    Ok(SymbolLookup::Unique(Box::new(sym)))
}

pub(super) fn extract_symbol(
    parsed: &ParsedSource,
    selector: &str,
    slice_kind: SliceKind,
    target_label: &str,
) -> Result<EvidenceResult, ClaimLockError> {
    let sym = match resolve_symbol_matches(parsed, selector, slice_kind, target_label)? {
        SymbolLookup::Exists => return Ok(make_evidence("exists".to_owned(), None)),
        SymbolLookup::Unique(sym) => sym,
    };
    extract_resolved_symbol(parsed, &sym, selector, slice_kind, target_label)
}

pub(super) fn extract_resolved_symbol(
    parsed: &ParsedSource,
    sym: &SymbolMatch<'_>,
    selector: &str,
    slice_kind: SliceKind,
    target_label: &str,
) -> Result<EvidenceResult, ClaimLockError> {
    if slice_kind == SliceKind::Exists {
        return Ok(make_evidence("exists".to_owned(), None));
    }
    let mut budget = ExtractionBudget::for_symbol(sym);
    match slice_kind {
        SliceKind::Exists => unreachable!(),
        SliceKind::Value => extract_symbol_value(parsed, sym, selector, target_label, &mut budget),
        SliceKind::Signature => {
            let go_import_map = if parsed.lang_id() == LanguageId::Go {
                if parsed.has_import_parse_error() {
                    return Err(ClaimLockError::broken_target(
                        target_label,
                        "syntax error in target file imports prevents accurate signature extraction",
                    ));
                }
                let imports = parsed.imports();
                if imports.exhausted {
                    return Err(ClaimLockError::broken_target(
                        target_label,
                        "target file imports exceed extraction budget for signature extraction",
                    ));
                }
                Some(&imports.map)
            } else {
                None
            };
            let canonical = normalize_symbol_cst_cached(
                parsed,
                sym,
                true,
                go_import_map,
                target_label,
                &mut budget,
            )?;
            let snapshot =
                extract_readable_signature_cached(parsed, sym, target_label, &mut budget)?;
            Ok(make_evidence(canonical, Some(snapshot)))
        }
        SliceKind::Deps => {
            if parsed.has_import_parse_error() {
                return Err(ClaimLockError::broken_target(
                    target_label,
                    "syntax error in target file imports prevents accurate dependency extraction",
                ));
            }
            if parsed.imports().exhausted {
                return Err(ClaimLockError::broken_target(
                    target_label,
                    "target file imports exceed extraction budget",
                ));
            }
            let items = extract_symbol_deps(parsed, sym, target_label, &mut budget)?;
            let total_len: usize = items.iter().map(|item| item.len().saturating_add(1)).sum();
            budget.charge_bytes(total_len, target_label)?;
            let mut canonical = String::with_capacity(total_len.saturating_sub(1));
            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    canonical.push('\n');
                }
                canonical.push_str(item);
            }
            Ok(make_evidence_self(canonical))
        }
        SliceKind::Body => {
            let canonical =
                normalize_symbol_cst_cached(parsed, sym, false, None, target_label, &mut budget)?;
            let snapshot = extract_readable_body_cached(parsed, sym, target_label, &mut budget)?;
            Ok(make_evidence(canonical, Some(snapshot)))
        }
    }
}

fn extract_symbol_value(
    parsed: &ParsedSource,
    sym: &SymbolMatch<'_>,
    selector: &str,
    target_label: &str,
    budget: &mut ExtractionBudget,
) -> Result<EvidenceResult, ClaimLockError> {
    let Some(val_node) = sym.value_node else {
        if is_js_ts_language(parsed.lang_id())
            && let Some(offset) = sym.ts_enum_offset
        {
            if let Some(base_node) = sym.ts_enum_base_node {
                let base_canon =
                    normalize_value_cst_cached(parsed, base_node, None, target_label, budget)?;
                let raw_base = extract_comment_stripped_text_budgeted(
                    parsed,
                    base_node,
                    target_label,
                    budget,
                )?;
                return Ok(make_evidence(
                    format!("{base_canon} (enum_offset +{offset})"),
                    Some(format!("{raw_base} + {offset}")),
                ));
            }
            return Ok(make_evidence(
                format!("(enum_value {offset})"),
                Some(offset.to_string()),
            ));
        }
        let detail = if parsed.lang_id() == LanguageId::Go
            && matches!(sym.node.kind(), "var_spec" | "const_spec")
            && sym.node.child_by_field_name("value").is_some()
        {
            format!(
                "slice 'value' is not supported for multi-variable tuple assignment '{selector}' (use 'body' or 'signature')"
            )
        } else {
            format!(
                "slice 'value' is not supported for symbol '{selector}' (not a constant, variable, field, or type alias)"
            )
        };
        return Err(ClaimLockError::unsupported_slice(target_label, detail));
    };
    let canonical =
        normalize_value_cst_cached(parsed, val_node, sym.go_iota_index, target_label, budget)?;
    let raw_snapshot =
        extract_comment_stripped_text_budgeted(parsed, val_node, target_label, budget)?;
    let snapshot = match sym.go_iota_index {
        Some(idx) if raw_snapshot == "iota" => format!("iota /* = {idx} */"),
        Some(idx) => format!("{raw_snapshot} /* iota = {idx} */"),
        None => raw_snapshot,
    };
    Ok(make_evidence(canonical, Some(snapshot)))
}

fn is_js_ts_language(id: LanguageId) -> bool {
    matches!(
        id,
        LanguageId::TypeScript | LanguageId::Tsx | LanguageId::JavaScript
    )
}

fn js_export_specifier_source(node: Node<'_>) -> Option<Node<'_>> {
    let export_stmt = match node.kind() {
        "export_specifier" => node.parent()?.parent()?,
        "namespace_export" => node.parent()?,
        _ => return None,
    };
    if export_stmt.kind() != "export_statement" {
        return None;
    }
    export_stmt.child_by_field_name("source")
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/treesitter/mod.rs"]
mod tests;
