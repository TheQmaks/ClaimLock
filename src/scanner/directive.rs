use std::path::Path;

use crate::config::{
    RepoMounts, ResolvedTargetPaths, VerifiedDirCache, resolve_directive_target_with_mounts,
};
use crate::errors::{ClaimLockError, truncate_error_target};
use crate::extractors::default_slice_for;
use crate::models::{Directive, DirectiveErrorItem, IssueKind, SliceKind};

#[cfg(test)]
#[path = "../../tests/unit/scanner/directive.rs"]
mod tests;

pub(super) const MAX_CLAIM_TEXT_BYTES: usize = 1024;
pub(super) const MAX_SELECTOR_BYTES: usize = 4_096;

type TargetResolveResult =
    Result<(String, ResolvedTargetPaths), (ClaimLockError, Option<String>, Vec<String>)>;

fn attach_target_res(
    mut item: Box<DirectiveErrorItem>,
    target_res: &TargetResolveResult,
) -> Box<DirectiveErrorItem> {
    match target_res {
        Ok((tp, resolved)) => {
            item.target_path = Some(tp.clone());
            item.resolved_target_path.clone_from(&resolved.physical);
            item.symlink_hops.clone_from(&resolved.symlink_hops);
        }
        Err((_, norm_path, hops)) => {
            item.target_path.clone_from(norm_path);
            item.symlink_hops.clone_from(hops);
        }
    }
    item
}

#[cfg(test)]
pub(super) fn parse_directive_body_with_root(
    body: &str,
    canonical_root: &Path,
    source: &str,
    line: usize,
    claim_text: String,
    dir_cache: Option<&VerifiedDirCache>,
) -> Result<Directive, Box<DirectiveErrorItem>> {
    parse_directive_body_with_mounts(
        body,
        canonical_root,
        &RepoMounts::default(),
        source,
        line,
        claim_text,
        dir_cache,
    )
}

pub(super) fn parse_directive_body_with_mounts(
    body: &str,
    canonical_root: &Path,
    mounts: &RepoMounts,
    source: &str,
    line: usize,
    claim_text: String,
    dir_cache: Option<&VerifiedDirCache>,
) -> Result<Directive, Box<DirectiveErrorItem>> {
    let mk_invalid = |raw_target: &str, detail: &str, claim: String| {
        make_dir_error(
            source,
            line,
            IssueKind::InvalidTarget,
            raw_target,
            detail,
            claim,
        )
    };
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return Err(mk_invalid(
            "",
            "missing target in claimlock directive",
            claim_text,
        ));
    }
    let (raw_path, selector, raw_target, rest) = match split_target_token(trimmed) {
        Ok(parsed) => parsed,
        Err((detail, parsed_path)) => {
            let mut item = mk_invalid(trimmed, &detail, claim_text);
            if let Some(path) = parsed_path.filter(|p| !p.is_empty()) {
                let target_res =
                    resolve_directive_target_with_mounts(canonical_root, mounts, &path, dir_cache);
                item = attach_target_res(item, &target_res);
            }
            return Err(item);
        }
    };
    if raw_path.is_empty() {
        return Err(mk_invalid(
            &raw_target,
            "target file path must not be empty",
            claim_text,
        ));
    }
    let target_res =
        resolve_directive_target_with_mounts(canonical_root, mounts, &raw_path, dir_cache);
    if selector.as_deref() == Some("") {
        return Err(attach_target_res(
            mk_invalid(
                &raw_target,
                "selector after '#' must not be empty",
                claim_text,
            ),
            &target_res,
        ));
    }
    let (slice_opt, id) = parse_directive_modifiers(rest, source, line, &raw_target, &claim_text)
        .map_err(|item| attach_target_res(item, &target_res))?;
    let (target_path, resolved_paths) = target_res.map_err(|(err, norm_path, symlink_hops)| {
        let mut item = mk_invalid(&raw_target, &err.into_target_issue().1, claim_text.clone());
        item.target_path = norm_path;
        item.symlink_hops = symlink_hops;
        item
    })?;
    let slice = slice_opt.unwrap_or_else(|| default_slice_for(&target_path, selector.as_deref()));
    Ok(Directive {
        source: source.to_owned(),
        line,
        target_path,
        resolved_target_path: resolved_paths.physical,
        symlink_hops: resolved_paths.symlink_hops,
        selector,
        slice,
        id,
        claim_text,
        raw_target,
    })
}

pub(super) fn make_dir_error(
    source: &str,
    line: usize,
    kind: IssueKind,
    raw_target: &str,
    detail: &str,
    claim_text: String,
) -> Box<DirectiveErrorItem> {
    Box::new(DirectiveErrorItem {
        source: source.to_owned(),
        line,
        kind,
        raw_target: truncate_error_target(raw_target),
        target_path: None,
        resolved_target_path: None,
        symlink_hops: Vec::new(),
        slice: None,
        id: String::new(),
        detail: detail.to_owned(),
        claim_text,
    })
}

type ParsedTargetParts<'a> = (String, Option<String>, String, &'a str);
type TargetParseError = (String, Option<String>);

pub(super) fn split_target_token(input: &str) -> Result<ParsedTargetParts<'_>, TargetParseError> {
    if let Some(after_open) = input.strip_prefix('"') {
        let mut path_buf = String::new();
        let mut chars = after_open.char_indices();
        let mut close_idx = None;
        while let Some((idx, ch)) = chars.next() {
            if ch == '\\' {
                if let Some((_, escaped)) = chars.next() {
                    path_buf.push(escaped);
                } else {
                    return Err(("unterminated escape in quoted target path".to_owned(), None));
                }
            } else if ch == '"' {
                close_idx = Some(idx);
                break;
            } else {
                path_buf.push(ch);
            }
        }
        let Some(end_quote) = close_idx else {
            return Err(("unclosed quote in target path".to_owned(), None));
        };
        let after_quote = &after_open[end_quote + 1..];
        let (selector, rest, raw_end) = if let Some(after_hash) = after_quote.strip_prefix('#') {
            let sel_len = find_selector_end(after_hash).map_err(|d| (d, Some(path_buf.clone())))?;
            let sel = after_hash[..sel_len].to_string();
            (
                Some(sel),
                after_hash[sel_len..].trim(),
                1 + end_quote + 1 + 1 + sel_len,
            )
        } else if after_quote.is_empty() || after_quote.starts_with(char::is_whitespace) {
            (None, after_quote.trim(), 1 + end_quote + 1)
        } else {
            return Err((
                "expected whitespace or '#' after quoted target path".to_owned(),
                Some(path_buf),
            ));
        };
        let raw_target = input[..raw_end].to_string();
        return Ok((path_buf, selector, raw_target, rest));
    }

    let ws_idx = input.find(char::is_whitespace).unwrap_or(input.len());
    let hash_idx = input.find('#');
    if let Some(h_idx) = hash_idx
        && h_idx < ws_idx
    {
        let after_hash = &input[h_idx + 1..];
        let path_part = input[..h_idx].to_string();
        let sel_len = find_selector_end(after_hash).map_err(|d| (d, Some(path_part.clone())))?;
        let raw_end = h_idx + 1 + sel_len;
        let selector = Some(after_hash[..sel_len].to_string());
        let raw_target = input[..raw_end].to_string();
        let rest = input[raw_end..].trim();
        return Ok((path_part, selector, raw_target, rest));
    }

    let token = &input[..ws_idx];
    let rest = input[ws_idx..].trim();
    Ok((token.to_owned(), None, token.to_owned(), rest))
}

/// Finds the byte end of a selector token, preserving bracketed keys/predicates and
/// parenthesized parameter lists; quotes open inside `[...]` only after `[` or the first `=`.
fn find_selector_end(after_hash: &str) -> Result<usize, String> {
    let mut in_bracket = false;
    let mut paren_depth: usize = 0;
    let mut quote: Option<char> = None;
    let mut bracket_seen_eq = false;
    let mut bracket_can_quote = false;
    let mut chars = after_hash.char_indices();

    while let Some((idx, ch)) = chars.next() {
        if idx >= MAX_SELECTOR_BYTES {
            if idx == MAX_SELECTOR_BYTES
                && quote.is_none()
                && !in_bracket
                && paren_depth == 0
                && ch.is_whitespace()
            {
                return Ok(idx);
            }
            return Err(format!(
                "target selector exceeds maximum of {MAX_SELECTOR_BYTES} bytes"
            ));
        }
        if let Some(q) = quote {
            if ch == '\\' && chars.next().is_none() {
                return Err("unterminated escape in target selector".to_owned());
            } else if ch == q {
                quote = None;
            }
            continue;
        }
        match ch {
            '[' if !in_bracket => {
                in_bracket = true;
                bracket_seen_eq = false;
                bracket_can_quote = true;
            }
            ']' => in_bracket = false,
            '(' if !in_bracket => paren_depth += 1,
            ')' if !in_bracket => paren_depth = paren_depth.saturating_sub(1),
            '"' | '\'' if in_bracket && bracket_can_quote => {
                quote = Some(ch);
                bracket_can_quote = false;
            }
            '=' if in_bracket && !bracket_seen_eq => {
                bracket_seen_eq = true;
                bracket_can_quote = true;
            }
            ' ' | '\t' if in_bracket && bracket_seen_eq => {}
            c if c.is_whitespace() && !in_bracket && paren_depth == 0 => return Ok(idx),
            _ if in_bracket => bracket_can_quote = false,
            _ => {}
        }
    }

    if quote.is_some() {
        Err("unclosed quote in target selector".to_owned())
    } else if in_bracket {
        Err("unclosed '[' in target selector".to_owned())
    } else if paren_depth > 0 {
        Err("unclosed '(' in target selector".to_owned())
    } else if after_hash.len() > MAX_SELECTOR_BYTES {
        Err(format!(
            "target selector exceeds maximum of {MAX_SELECTOR_BYTES} bytes"
        ))
    } else {
        Ok(after_hash.len())
    }
}

fn parse_directive_modifiers(
    rest: &str,
    source: &str,
    line: usize,
    raw_target: &str,
    claim_text: &str,
) -> Result<(Option<SliceKind>, String), Box<DirectiveErrorItem>> {
    let mut slice_opt: Option<SliceKind> = None;
    let mut id_opt: Option<String> = None;
    let mk_err = |kind, detail: &str| {
        make_dir_error(
            source,
            line,
            kind,
            raw_target,
            detail,
            claim_text.to_owned(),
        )
    };
    let inv = |detail: &str| mk_err(IssueKind::InvalidTarget, detail);

    for token in rest.split_whitespace() {
        if token.starts_with('(') {
            if !token.ends_with(')') || token.len() < 2 {
                return Err(inv(&format!("malformed slice modifier '{token}'")));
            }
            if slice_opt.is_some() {
                return Err(inv("duplicate slice modifier in directive"));
            }
            let inner = &token[1..token.len() - 1];
            let parsed = inner
                .parse::<SliceKind>()
                .map_err(|msg| mk_err(IssueKind::UnsupportedSlice, &msg))?;
            slice_opt = Some(parsed);
        } else if let Some(slug) = token.strip_prefix("id=") {
            if id_opt.is_some() {
                return Err(inv("duplicate id= modifier in directive"));
            }
            if !is_valid_id_slug(slug) {
                return Err(inv(&format!(
                    "invalid id '{slug}' (must match [a-zA-Z0-9._-]+)"
                )));
            }
            id_opt = Some(slug.to_owned());
        } else {
            return Err(inv(&format!(
                "unexpected token '{token}' in claimlock directive"
            )));
        }
    }

    Ok((slice_opt, id_opt.unwrap_or_default()))
}

fn is_valid_id_slug(slug: &str) -> bool {
    !slug.is_empty()
        && slug
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

pub(super) fn strip_claimlock_prefix(text: &str) -> Option<&str> {
    let trimmed = text.trim();
    let rest = trimmed.strip_prefix("claimlock:")?;
    if rest.is_empty() || rest.starts_with(char::is_whitespace) {
        Some(rest.trim())
    } else {
        None
    }
}

pub(super) fn truncate_claim_text(text: &str) -> String {
    if text.len() <= MAX_CLAIM_TEXT_BYTES {
        return text.to_owned();
    }
    let mut cut = MAX_CLAIM_TEXT_BYTES;
    while cut > 0 && !text.is_char_boundary(cut) {
        cut -= 1;
    }
    text[..cut].to_string()
}
