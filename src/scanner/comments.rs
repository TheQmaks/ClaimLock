use std::collections::HashMap;

use crate::extractors::languages::{LanguageId, extract_comment_nodes};

use super::generic_strings::GenericScanState;
use super::syntax_table::{CommentKind, generic_comment_syntax_for_path};
use super::{MAX_DIRECTIVES_PER_FILE, RawDirective, strip_claimlock_prefix, truncate_claim_text};

#[derive(Debug, Clone)]
struct CommentLineInfo {
    indent: usize,
    block_id: Option<usize>,
    text: String,
    is_directive: bool,
}

pub(super) fn scan_treesitter_comments(lang_id: LanguageId, text: &str) -> Vec<RawDirective> {
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    let lines: Vec<&str> = text.split('\n').collect();
    let mut comment_lines: Vec<Option<CommentLineInfo>> = vec![None; lines.len()];
    let mut found: Vec<(usize, String, Option<String>)> = Vec::new();
    let mut next_block_id = 1usize;

    for comment in extract_comment_nodes(lang_id, text) {
        let kind = if comment.text.trim_start().starts_with("/*") {
            CommentKind::Block
        } else {
            CommentKind::Line
        };
        let block_id = if comment.end_line > comment.start_line {
            let id = next_block_id;
            next_block_id += 1;
            Some(id)
        } else {
            None
        };
        for (offset, raw_part) in comment.text.split('\n').enumerate() {
            let line_no = comment.start_line + offset;
            let Some(line_idx) = line_no.checked_sub(1) else {
                continue;
            };
            if line_idx >= lines.len() {
                continue;
            }
            let full_line = lines[line_idx];
            let inline_prefix = if offset == 0 {
                let prefix = full_line.get(..comment.start_col).map_or("", str::trim);
                if prefix.is_empty() {
                    None
                } else {
                    Some(truncate_claim_text(prefix))
                }
            } else {
                None
            };
            let stripped = strip_comment_decorations(raw_part, kind);
            let dir_body = strip_claimlock_prefix(stripped);
            if inline_prefix.is_none() {
                let indent = full_line.len() - full_line.trim_start_matches([' ', '\t']).len();
                comment_lines[line_idx] = Some(CommentLineInfo {
                    indent,
                    block_id,
                    text: stripped.to_owned(),
                    is_directive: dir_body.is_some(),
                });
            }
            if let Some(body) = dir_body
                && found.len() <= MAX_DIRECTIVES_PER_FILE
            {
                found.push((line_no, body.to_owned(), inline_prefix));
            }
        }
    }

    build_code_raw_directives(&lines, &comment_lines, found)
}

pub(super) fn scan_generic_comments(rel_path: &str, text: &str) -> Vec<RawDirective> {
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    let syntax = generic_comment_syntax_for_path(rel_path);
    let lines: Vec<&str> = text.split('\n').collect();
    let mut comment_lines: Vec<Option<CommentLineInfo>> = vec![None; lines.len()];
    let mut found: Vec<(usize, String, Option<String>)> = Vec::new();
    let mut lex = GenericScanState::new();

    for idx in 0..lines.len() {
        let line = lines[idx];
        let (code_outside, segments) = lex.extract_line_segments_in_lines(&lines, idx, syntax);
        if segments.is_empty() {
            continue;
        }
        let inline_prefix = if code_outside.trim().is_empty() {
            None
        } else {
            Some(truncate_claim_text(code_outside.trim()))
        };
        let indent = line.len() - line.trim_start_matches([' ', '\t']).len();

        let mut line_non_dir_texts: Vec<String> = Vec::new();
        let mut line_has_dir = false;
        let mut line_block_id: Option<usize> = None;

        for (comment_raw, seg_block_id, kind) in segments {
            let stripped = strip_comment_decorations(comment_raw, kind);
            let dir_body = match kind {
                CommentKind::LineContinuation {
                    allow_directive: false,
                } => None,
                CommentKind::Line
                | CommentKind::LineContinuation {
                    allow_directive: true,
                }
                | CommentKind::Block => strip_claimlock_prefix(stripped),
            };
            if seg_block_id.is_some() {
                line_block_id = seg_block_id;
            }
            if let Some(body) = dir_body {
                line_has_dir = true;
                if found.len() <= MAX_DIRECTIVES_PER_FILE {
                    found.push((idx + 1, body.to_owned(), inline_prefix.clone()));
                }
            } else if !stripped.is_empty() {
                line_non_dir_texts.push(stripped.to_owned());
            }
        }

        if inline_prefix.is_none() {
            let text_joined = line_non_dir_texts.join(" ");
            comment_lines[idx] = Some(CommentLineInfo {
                indent,
                block_id: line_block_id,
                text: text_joined,
                is_directive: line_has_dir && line_non_dir_texts.is_empty(),
            });
        }
    }

    build_code_raw_directives(&lines, &comment_lines, found)
}

fn strip_comment_decorations(raw: &str, kind: CommentKind) -> &str {
    match kind {
        CommentKind::Line => {
            let s = raw.trim();
            if let Some(rest) = s.strip_prefix("//") {
                return rest.trim_start_matches(['/', '!']).trim();
            }
            if let Some(rest) = s.strip_prefix("--") {
                return rest.trim();
            }
            if let Some(rest) = s.strip_prefix('#') {
                return rest.trim();
            }
            s
        }
        CommentKind::LineContinuation { .. } => raw.trim(),
        CommentKind::Block => {
            let mut s = raw.trim();
            if let Some(rest) = s.strip_prefix("/*") {
                s = rest;
                if let Some(body) = s.strip_suffix("*/") {
                    s = body.trim_end_matches('*');
                }
                return s.trim_start_matches(['*', '!']).trim();
            }
            if let Some(rest) = s.strip_suffix("*/") {
                s = rest.trim_end_matches('*').trim_start();
                return s.trim_start_matches('*').trim();
            }
            if s.starts_with('*') {
                return s.trim_start_matches('*').trim();
            }
            s
        }
    }
}

fn build_code_raw_directives(
    lines: &[&str],
    comment_lines: &[Option<CommentLineInfo>],
    found: Vec<(usize, String, Option<String>)>,
) -> Vec<RawDirective> {
    if found.is_empty() {
        return Vec::new();
    }
    let group_starts = compute_comment_group_starts(comment_lines);
    let mut out = Vec::with_capacity(found.len());
    let mut block_cache: HashMap<usize, String> = HashMap::new();
    for (line_no, body, inline_prefix) in found {
        let claim_text = if let Some(prefix) = inline_prefix {
            truncate_claim_text(&prefix)
        } else {
            let idx = line_no - 1;
            let group_start = group_starts[idx];
            block_cache
                .entry(group_start)
                .or_insert_with(|| {
                    truncate_claim_text(&extract_comment_block_claim(
                        lines,
                        comment_lines,
                        group_start,
                    ))
                })
                .clone()
        };
        out.push(RawDirective {
            line: line_no,
            body,
            claim_text,
        });
    }
    out
}

fn compute_comment_group_starts(comment_lines: &[Option<CommentLineInfo>]) -> Vec<usize> {
    let mut group_starts = Vec::with_capacity(comment_lines.len());
    let mut current_start = 0usize;
    let mut prev_info: Option<&CommentLineInfo> = None;

    for (idx, slot) in comment_lines.iter().enumerate() {
        let curr_info = slot.as_ref();
        let continues = match (prev_info, curr_info) {
            (Some(prev), Some(curr)) => same_comment_group(prev, curr),
            _ => false,
        };
        if !continues {
            current_start = idx;
        }
        group_starts.push(current_start);
        prev_info = curr_info;
    }

    group_starts
}

fn same_comment_group(a: &CommentLineInfo, b: &CommentLineInfo) -> bool {
    match (a.block_id, b.block_id) {
        (Some(id_a), Some(id_b)) => id_a == id_b,
        (None, None) => a.indent == b.indent,
        _ => false,
    }
}

fn extract_comment_block_claim(
    lines: &[&str],
    comment_lines: &[Option<CommentLineInfo>],
    group_start: usize,
) -> String {
    let Some(ref info) = comment_lines[group_start] else {
        return String::new();
    };

    let mut end = group_start;
    while end + 1 < lines.len() {
        match &comment_lines[end + 1] {
            Some(next) if same_comment_group(info, next) => end += 1,
            _ => break,
        }
    }

    let sibling_comments: Vec<&str> = comment_lines[group_start..=end]
        .iter()
        .filter_map(|opt| opt.as_ref())
        .filter(|c| !c.is_directive && !c.text.is_empty())
        .map(|c| c.text.as_str())
        .collect();
    if !sibling_comments.is_empty() {
        return sibling_comments.join("\n");
    }

    for &line in &lines[(end + 1)..] {
        let trimmed = line.trim();
        if !trimmed.is_empty() {
            return trimmed.to_owned();
        }
    }
    String::new()
}

#[cfg(test)]
#[path = "../../tests/unit/scanner/comments.rs"]
mod tests;
