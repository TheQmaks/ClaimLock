use regex::{Regex, RegexBuilder};

use crate::errors::ClaimLockError;
use crate::extractors::{make_evidence, make_evidence_self};
use crate::models::{CompactEvidence, EvidenceResult, SliceKind};

use super::cache::TreeMemoKey;
use super::{
    ParsedSource, SymbolLookup, extract_symbol, extract_whole_file, resolve_symbol_matches,
};

const MAX_DEP_REGEX_SIZE_BYTES: usize = 1024 * 1024;
const MAX_DEP_REGEX_DFA_BYTES: usize = 1024 * 1024;

#[derive(Debug)]
pub(super) enum DepFilter {
    Prefix { raw: String },
    Regex { raw: String, regex: Regex },
}

impl DepFilter {
    pub(super) fn matches(&self, entry: &str) -> bool {
        let bare = entry
            .strip_prefix("import:")
            .or_else(|| entry.strip_prefix("call:"))
            .unwrap_or(entry);
        match self {
            Self::Prefix { raw } => {
                if raw.starts_with("import:") || raw.starts_with("call:") {
                    matches_dep_segment_prefix(entry, raw)
                } else {
                    matches_dep_segment_prefix(bare, raw)
                }
            }
            Self::Regex { regex, .. } => regex.is_match(bare) || regex.is_match(entry),
        }
    }

    pub(super) fn display_label(&self) -> String {
        match self {
            Self::Prefix { raw } => format!("[dep={raw:?}]"),
            Self::Regex { raw, .. } => format!("[dep~={raw:?}]"),
        }
    }

    pub(super) fn cache_key(&self) -> String {
        match self {
            Self::Prefix { raw } => format!("={raw}"),
            Self::Regex { raw, .. } => format!("~={raw}"),
        }
    }
}

fn matches_dep_segment_prefix(candidate: &str, pat: &str) -> bool {
    let Some(rest) = candidate.strip_prefix(pat) else {
        return false;
    };
    rest.is_empty()
        || rest.starts_with('.')
        || rest.starts_with("::")
        || rest.starts_with('/')
        || rest.starts_with(':')
}

/// Splits an optional trailing dependency filter (`[dep="..."]` or `[dep~="..."]`) from a
/// code target selector (`file.rs#[dep="pubgrub"]`, `file.rs#run[dep="dotenvy"]`).
/// Returns `Ok((Some(selector), None))` unchanged when no trailing `dep` predicate is present.
pub(super) fn split_dep_filter_selector<'a>(
    selector: &'a str,
    target_label: &str,
) -> Result<(Option<&'a str>, Option<DepFilter>), ClaimLockError> {
    let trimmed = selector.trim();
    if !trimmed.ends_with(']') {
        return Ok((Some(selector), None));
    }
    let Some(open_idx) = find_matching_trailing_bracket(trimmed) else {
        return Ok((Some(selector), None));
    };
    let inner = trimmed[open_idx + 1..trimmed.len() - 1].trim();
    let Some(after_key) = strip_dep_predicate_key(inner) else {
        return Ok((Some(selector), None));
    };
    let filter = parse_dep_filter_rhs(after_key, target_label)?;
    let prefix = trimmed[..open_idx].trim();
    let base_sym = (!prefix.is_empty()).then_some(prefix);
    Ok((base_sym, Some(filter)))
}

fn find_matching_trailing_bracket(s: &str) -> Option<usize> {
    let mut quote: Option<char> = None;
    let mut chars = s.char_indices();
    let mut last_open: Option<usize> = None;
    let mut depth = 0usize;
    let mut paren_depth = 0usize;

    while let Some((idx, ch)) = chars.next() {
        if let Some(q) = quote {
            if ch == '\\' {
                let _ = chars.next();
            } else if ch == q {
                quote = None;
            }
            continue;
        }
        match ch {
            '(' if depth == 0 => paren_depth += 1,
            ')' if depth == 0 => paren_depth = paren_depth.saturating_sub(1),
            '[' if paren_depth == 0 => {
                if depth == 0 {
                    last_open = Some(idx);
                }
                depth += 1;
            }
            ']' if paren_depth == 0 && depth > 0 => {
                depth -= 1;
                if depth == 0 && idx + 1 == s.len() {
                    return last_open;
                }
            }
            '"' | '\'' if depth > 0 => quote = Some(ch),
            _ => {}
        }
    }
    None
}

fn strip_dep_predicate_key(inner: &str) -> Option<&str> {
    let rest = inner.strip_prefix("dep")?;
    let trimmed = rest.trim_start();
    if trimmed.starts_with("~=") || trimmed.starts_with('=') {
        Some(trimmed)
    } else {
        None
    }
}

fn parse_dep_filter_rhs(after_key: &str, target_label: &str) -> Result<DepFilter, ClaimLockError> {
    if let Some(rhs) = after_key.strip_prefix("~=") {
        let rhs = rhs.trim();
        let pattern = parse_quoted_value(rhs, true).ok_or_else(|| {
            ClaimLockError::invalid_target(
                target_label,
                "dependency regex filter '[dep~=...]' requires a non-empty quoted pattern",
            )
        })?;
        let regex = RegexBuilder::new(&pattern)
            .size_limit(MAX_DEP_REGEX_SIZE_BYTES)
            .dfa_size_limit(MAX_DEP_REGEX_DFA_BYTES)
            .build()
            .map_err(|err| {
                ClaimLockError::broken_target(
                    target_label,
                    format!("invalid dependency regex filter '[dep~={pattern:?}]': {err}"),
                )
            })?;
        return Ok(DepFilter::Regex {
            raw: pattern,
            regex,
        });
    }

    let rhs = after_key.strip_prefix('=').unwrap_or("").trim();
    if rhs.is_empty() {
        return Err(ClaimLockError::invalid_target(
            target_label,
            "dependency filter '[dep=...]' value must not be empty",
        ));
    }
    let raw = if rhs.starts_with('"') || rhs.starts_with('\'') {
        parse_quoted_value(rhs, false).ok_or_else(|| {
            ClaimLockError::invalid_target(
                target_label,
                "malformed quoted value in dependency filter '[dep=...]'",
            )
        })?
    } else {
        rhs.to_owned()
    };
    if raw.is_empty() {
        return Err(ClaimLockError::invalid_target(
            target_label,
            "dependency filter '[dep=...]' value must not be empty",
        ));
    }
    Ok(DepFilter::Prefix { raw })
}

fn parse_quoted_value(input: &str, preserve_unknown_escapes: bool) -> Option<String> {
    let mut chars = input.chars();
    let quote = chars.next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    let mut out = String::new();
    let mut closed = false;
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            let next = chars.next()?;
            if preserve_unknown_escapes && next != '\\' && next != quote {
                out.push('\\');
            }
            out.push(next);
        } else if ch == quote {
            closed = true;
            break;
        } else {
            out.push(ch);
        }
    }
    (closed && chars.next().is_none() && !out.is_empty()).then_some(out)
}

pub(super) fn extract_filtered_deps(
    parsed: &ParsedSource,
    base_sel: Option<&str>,
    filter: &DepFilter,
    slice_kind: SliceKind,
    target_label: &str,
) -> Result<EvidenceResult, ClaimLockError> {
    if !matches!(slice_kind, SliceKind::Deps | SliceKind::Exists) {
        return Err(ClaimLockError::unsupported_slice(
            target_label,
            format!(
                "dependency filter '{}' is only supported with 'deps' or 'exists' slices",
                filter.display_label()
            ),
        ));
    }
    let raw_deps = match base_sel {
        None => extract_whole_file(parsed, SliceKind::Deps, target_label)?.canonical,
        Some(sym_sel) => extract_symbol(parsed, sym_sel, SliceKind::Deps, target_label)?.canonical,
    };
    let matched: Vec<&str> = raw_deps
        .lines()
        .filter(|line| !line.is_empty() && filter.matches(line))
        .collect();
    if matched.is_empty() {
        return Err(ClaimLockError::broken_target(
            target_label,
            format!("no dependency matching {} found", filter.display_label()),
        ));
    }
    if slice_kind == SliceKind::Exists {
        Ok(make_evidence("exists".to_owned(), None))
    } else {
        Ok(make_evidence_self(matched.join("\n")))
    }
}

pub(super) fn extract_filtered_deps_compact(
    parsed: &ParsedSource,
    base_sel: Option<&str>,
    filter: &DepFilter,
    slice_kind: SliceKind,
    target_label: &str,
) -> Result<CompactEvidence, ClaimLockError> {
    let base_node_id = match base_sel {
        None => None,
        Some(sym_sel) => {
            if !matches!(slice_kind, SliceKind::Deps | SliceKind::Exists) {
                return extract_filtered_deps(parsed, base_sel, filter, slice_kind, target_label)
                    .map(CompactEvidence::from);
            }
            match resolve_symbol_matches(parsed, sym_sel, SliceKind::Deps, target_label)? {
                SymbolLookup::Unique(sym) => Some(sym.node.id()),
                SymbolLookup::Exists => None,
            }
        }
    };
    let key = TreeMemoKey::FilteredDeps {
        base_node_id,
        filter_key: filter.cache_key(),
        slice_kind,
    };
    if let Some(hit) = parsed.get_memo(&key) {
        return Ok(hit);
    }
    let compact = CompactEvidence::from(extract_filtered_deps(
        parsed,
        base_sel,
        filter,
        slice_kind,
        target_label,
    )?);
    parsed.insert_memo(key, compact.clone());
    Ok(compact)
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/treesitter/dep_filter.rs"]
mod tests;
