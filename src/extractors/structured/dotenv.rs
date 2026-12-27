use std::collections::BTreeMap;

use crate::errors::ClaimLockError;
use crate::extractors::{make_evidence, make_evidence_self};
use crate::models::{EvidenceResult, SliceKind};

use super::StructuredBudget;

pub(crate) fn extract_from_env(
    entries: &BTreeMap<String, String>,
    target_label: &str,
    selector: Option<&str>,
    slice_kind: SliceKind,
) -> Result<EvidenceResult, ClaimLockError> {
    if let Some(key) = selector {
        let Some(val) = entries.get(key) else {
            return Err(ClaimLockError::broken_target(
                target_label,
                format!("key '{key}' not found in env file"),
            ));
        };
        if slice_kind == SliceKind::Exists {
            return Ok(make_evidence("exists".to_owned(), None));
        }
        let canonical = serde_json::to_string(val).unwrap_or_else(|_| format!("\"{val}\""));
        return Ok(make_evidence_self(canonical));
    }

    if slice_kind == SliceKind::Exists {
        return Ok(make_evidence("exists".to_owned(), None));
    }

    let canonical = entries
        .iter()
        .map(|(k, v)| {
            let escaped = serde_json::to_string(v).unwrap_or_else(|_| format!("\"{v}\""));
            format!("{k}={escaped}")
        })
        .collect::<Vec<_>>()
        .join("\n");
    Ok(make_evidence_self(canonical))
}

#[cfg(test)]
pub(crate) fn parse_dotenv(content: &str) -> BTreeMap<String, String> {
    parse_dotenv_bounded(content, ".env")
        .map(|(entries, _)| entries)
        .unwrap_or_default()
}

pub(crate) fn parse_dotenv_bounded(
    content: &str,
    target_label: &str,
) -> Result<(BTreeMap<String, String>, usize), ClaimLockError> {
    let content = content.strip_prefix('\u{FEFF}').unwrap_or(content);
    let mut map = BTreeMap::new();
    let mut budget = StructuredBudget::new("env");
    let bytes = content.as_bytes();
    let mut pos = 0usize;

    while pos < bytes.len() {
        while pos < bytes.len() && matches!(bytes[pos], b' ' | b'\t') {
            pos += 1;
        }
        if pos >= bytes.len() {
            break;
        }
        if bytes[pos] == b'\n' {
            pos += 1;
            continue;
        }
        if bytes[pos] == b'#' {
            pos = skip_to_next_line(bytes, pos);
            continue;
        }

        if let Some(after_export) = content[pos..].strip_prefix("export")
            && after_export.starts_with([' ', '\t'])
        {
            pos += "export".len();
            while pos < bytes.len() && matches!(bytes[pos], b' ' | b'\t') {
                pos += 1;
            }
        }

        let key_start = pos;
        let mut eq_pos = None;
        while pos < bytes.len() && bytes[pos] != b'\n' {
            if bytes[pos] == b'=' {
                eq_pos = Some(pos);
                break;
            }
            pos += 1;
        }
        let Some(eq_idx) = eq_pos else {
            pos = skip_to_next_line(bytes, pos);
            continue;
        };
        let key = content[key_start..eq_idx].trim();
        pos = eq_idx + 1;
        if key.is_empty() {
            pos = skip_to_next_line(bytes, pos);
            continue;
        }

        let ws_start = pos;
        while pos < bytes.len() && matches!(bytes[pos], b' ' | b'\t') {
            pos += 1;
        }
        let had_leading_ws = pos > ws_start;
        let val = parse_env_value_stateful(content, &mut pos, had_leading_ws);
        // Account for per-entry BTreeMap String headers and node slot overhead.
        let entry_bytes = key.len().saturating_add(val.len()).saturating_add(64);
        budget.charge_target(entry_bytes, 0, target_label)?;
        map.insert(key.to_owned(), val);
    }

    Ok((map, budget.bytes()))
}

fn skip_to_next_line(bytes: &[u8], mut pos: usize) -> usize {
    while pos < bytes.len() && bytes[pos] != b'\n' {
        pos += 1;
    }
    if pos < bytes.len() && bytes[pos] == b'\n' {
        pos + 1
    } else {
        pos
    }
}

fn parse_env_value_stateful(content: &str, pos: &mut usize, had_leading_ws: bool) -> String {
    let bytes = content.as_bytes();
    if *pos >= bytes.len() {
        return String::new();
    }
    if bytes[*pos] == b'\n' {
        *pos += 1;
        return String::new();
    }

    if bytes[*pos] == b'"' {
        if let Some((val, next_pos)) = parse_double_quoted_env_at(content, *pos + 1) {
            *pos = next_pos;
            return val;
        }
    } else if bytes[*pos] == b'\''
        && let Some((val, next_pos)) = parse_single_quoted_env_at(content, *pos + 1)
    {
        *pos = next_pos;
        return val;
    }

    let start = *pos;
    let mut end = start;
    while end < bytes.len() && bytes[end] != b'\n' {
        end += 1;
    }
    *pos = if end < bytes.len() { end + 1 } else { end };
    strip_unquoted_env_comment(&content[start..end], had_leading_ws)
}

fn parse_double_quoted_env_at(content: &str, after_open: usize) -> Option<(String, usize)> {
    let mut out = String::new();
    let mut chars = content[after_open..].char_indices();
    while let Some((rel_idx, ch)) = chars.next() {
        match ch {
            '\\' => match chars.next() {
                Some((_, 'n')) => out.push('\n'),
                Some((_, 'r')) => out.push('\r'),
                Some((_, 't')) => out.push('\t'),
                Some((_, '"')) => out.push('"'),
                Some((_, '\\')) | None => out.push('\\'),
                Some((_, other)) => {
                    out.push('\\');
                    out.push(other);
                }
            },
            '"' => {
                let next = finish_quoted_env_line(content, after_open + rel_idx + 1)?;
                return Some((out, next));
            }
            other => out.push(other),
        }
    }
    None
}

fn parse_single_quoted_env_at(content: &str, after_open: usize) -> Option<(String, usize)> {
    let rel_end = content[after_open..].find('\'')?;
    let val = content[after_open..after_open + rel_end].to_owned();
    let next = finish_quoted_env_line(content, after_open + rel_end + 1)?;
    Some((val, next))
}

fn finish_quoted_env_line(content: &str, close_after: usize) -> Option<usize> {
    let bytes = content.as_bytes();
    let line_end = bytes[close_after..]
        .iter()
        .position(|&b| b == b'\n')
        .map_or(bytes.len(), |off| close_after + off);
    let trailing = content[close_after..line_end].trim_start();
    if trailing.is_empty() || trailing.starts_with('#') {
        let next = if line_end < bytes.len() {
            line_end + 1
        } else {
            line_end
        };
        Some(next)
    } else {
        None
    }
}

fn strip_unquoted_env_comment(raw: &str, had_leading_ws: bool) -> String {
    let bytes = raw.as_bytes();
    if had_leading_ws && bytes.first() == Some(&b'#') {
        return String::new();
    }
    for i in 1..bytes.len() {
        if bytes[i] == b'#' && matches!(bytes[i - 1], b' ' | b'\t') {
            return raw[..i].trim_end().to_owned();
        }
    }
    raw.trim_end().to_owned()
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/structured/dotenv.rs"]
mod tests;
