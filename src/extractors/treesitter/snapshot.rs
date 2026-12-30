use std::collections::HashSet;
use std::sync::Arc;

use tree_sitter::Node;

use crate::errors::ClaimLockError;
use crate::extractors::languages::{
    LanguageId, LanguageSpec, MAX_AST_DEPTH, SymbolMatch, node_text,
};

use super::normalize_delim::{is_skipped_private_class_member, should_skip_private_class_children};
use super::normalize_helpers::{
    StripChildrenPolicy, find_python_docstring_id, is_callable_with_body, is_java_field_declarator,
    strip_children_policy,
};
use super::py_signature::split_py_annotated_doc;
use super::{
    AstVisitCharger, ExtractionBudget, ParsedSource, is_go_compiler_directive, is_js_ts_language,
    js_export_specifier_source,
};

pub(super) fn extract_readable_body_cached(
    parsed: &ParsedSource,
    sym: &SymbolMatch<'_>,
    target_label: &str,
    budget: &mut ExtractionBudget,
) -> Result<String, ClaimLockError> {
    let mut main_body =
        extract_comment_stripped_text_budgeted(parsed, sym.node, target_label, budget)?;
    append_go_const_annotations(&mut main_body, parsed, sym, target_label, budget)?;
    append_ts_enum_annotations(&mut main_body, parsed, sym, target_label, budget)?;
    assemble_symbol_snapshot(parsed, sym, main_body, target_label, budget)
}

fn extract_comment_stripped_text_cached(
    parsed: &ParsedSource,
    node: Node<'_>,
    target_label: &str,
    budget: &mut ExtractionBudget,
) -> Result<Arc<str>, ClaimLockError> {
    if let Some(hit) = parsed.get_subtree_snapshot(node.id()) {
        return Ok(hit);
    }
    let rendered = extract_comment_stripped_text_budgeted(parsed, node, target_label, budget)?;
    let arc: Arc<str> = Arc::from(rendered);
    parsed.insert_subtree_snapshot(node.id(), Arc::clone(&arc));
    Ok(arc)
}

fn append_go_const_annotations(
    main_piece: &mut String,
    parsed: &ParsedSource,
    sym: &SymbolMatch<'_>,
    target_label: &str,
    budget: &mut ExtractionBudget,
) -> Result<(), ClaimLockError> {
    if parsed.lang_id() != LanguageId::Go || sym.node.kind() != "const_spec" {
        return Ok(());
    }
    let inherited_type = match sym
        .node
        .child_by_field_name("type")
        .is_none()
        .then_some(sym.go_type_node)
        .flatten()
    {
        Some(ty) => {
            let text = extract_comment_stripped_text_cached(parsed, ty, target_label, budget)?;
            (!text.is_empty()).then_some(text)
        }
        None => None,
    };
    let inherited_val = match sym
        .node
        .child_by_field_name("value")
        .is_none()
        .then_some(sym.value_node)
        .flatten()
    {
        Some(val) => Some(extract_comment_stripped_text_cached(
            parsed,
            val,
            target_label,
            budget,
        )?),
        None => None,
    };
    if inherited_type.is_none() && inherited_val.is_none() && sym.go_iota_index.is_none() {
        return Ok(());
    }
    let extra_bytes = inherited_type
        .as_deref()
        .map_or(0, str::len)
        .saturating_add(inherited_val.as_deref().map_or(0, str::len));
    budget.charge_bytes(extra_bytes, target_label)?;
    main_piece.push_str(" /* ");
    if let Some(ty) = inherited_type.as_deref() {
        main_piece.push_str(ty);
        if inherited_val.is_some() || sym.go_iota_index.is_some() {
            main_piece.push(' ');
        }
    }
    if let Some(val) = inherited_val.as_deref() {
        main_piece.push_str("= ");
        main_piece.push_str(val);
        if let Some(iota_idx) = sym.go_iota_index {
            let iota_str = iota_idx.to_string();
            main_piece.push_str(" (iota = ");
            main_piece.push_str(&iota_str);
            main_piece.push(')');
        }
    } else if let Some(iota_idx) = sym.go_iota_index {
        let iota_str = iota_idx.to_string();
        if inherited_type.is_some() {
            main_piece.push_str("(iota = ");
            main_piece.push_str(&iota_str);
            main_piece.push(')');
        } else {
            main_piece.push_str("iota = ");
            main_piece.push_str(&iota_str);
        }
    }
    main_piece.push_str(" */");
    Ok(())
}

fn append_ts_enum_annotations(
    main_piece: &mut String,
    parsed: &ParsedSource,
    sym: &SymbolMatch<'_>,
    target_label: &str,
    budget: &mut ExtractionBudget,
) -> Result<(), ClaimLockError> {
    if !is_js_ts_language(parsed.lang_id()) {
        return Ok(());
    }
    let Some(offset) = sym.ts_enum_offset else {
        return Ok(());
    };
    if let Some(base) = sym.ts_enum_base_node {
        let base_text = extract_comment_stripped_text_cached(parsed, base, target_label, budget)?;
        budget.charge_bytes(base_text.len(), target_label)?;
        main_piece.push_str(" /* = ");
        main_piece.push_str(&base_text);
        main_piece.push_str(" + ");
        main_piece.push_str(&offset.to_string());
        main_piece.push_str(" */");
    } else {
        main_piece.push_str(" /* = ");
        main_piece.push_str(&offset.to_string());
        main_piece.push_str(" */");
    }
    Ok(())
}

fn assemble_symbol_snapshot(
    parsed: &ParsedSource,
    sym: &SymbolMatch<'_>,
    mut main_piece: String,
    target_label: &str,
    budget: &mut ExtractionBudget,
) -> Result<String, ClaimLockError> {
    let src = parsed.source_bytes();
    let mut parts: Vec<String> = Vec::with_capacity(sym.prefix_nodes.len() + 1);
    for &prefix in &sym.prefix_nodes {
        let rendered = extract_comment_stripped_text_cached(parsed, prefix, target_label, budget)?;
        if !rendered.is_empty() {
            budget.charge_bytes(rendered.len(), target_label)?;
            parts.push((*rendered).to_owned());
        }
    }
    let inline = join_inline_prefixes(&sym.inline_prefix_nodes, src);
    if is_js_ts_language(parsed.lang_id())
        && let Some(export_source) = js_export_specifier_source(sym.node)
    {
        main_piece.push_str(" from ");
        main_piece.push_str(node_text(export_source, src).trim());
    }
    let combined = if inline.is_empty() {
        main_piece
    } else if main_piece.is_empty() {
        inline
    } else {
        format!("{inline} {main_piece}")
    };
    if !combined.is_empty() {
        parts.push(combined);
    }
    Ok(parts.join("\n"))
}

fn join_inline_prefixes(nodes: &[Node<'_>], src: &[u8]) -> String {
    nodes
        .iter()
        .map(|&n| node_text(n, src).trim())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

pub(super) fn extract_readable_signature_cached(
    parsed: &ParsedSource,
    sym: &SymbolMatch<'_>,
    target_label: &str,
    budget: &mut ExtractionBudget,
) -> Result<String, ClaimLockError> {
    let mut main_piece = extract_node_signature_budgeted(parsed, sym.node, target_label, budget)?;
    append_go_const_annotations(&mut main_piece, parsed, sym, target_label, budget)?;
    append_ts_enum_annotations(&mut main_piece, parsed, sym, target_label, budget)?;
    assemble_symbol_snapshot(parsed, sym, main_piece, target_label, budget)
}

fn is_skippable_comment(
    node: Node<'_>,
    src: &[u8],
    spec: LanguageSpec,
    go_cgo_comments: Option<&HashSet<usize>>,
) -> bool {
    if !spec.comment_kinds.contains(&node.kind()) {
        return false;
    }
    !(spec.id == LanguageId::Go
        && (is_go_compiler_directive(node_text(node, src))
            || go_cgo_comments.is_some_and(|ids| ids.contains(&node.id()))))
}

#[cfg(test)]
pub(super) fn extract_comment_stripped_text(
    node: Node<'_>,
    source: &str,
    spec: LanguageSpec,
) -> String {
    let mut skip_ranges = Vec::new();
    let mut visits = AstVisitCharger::new(None, "");
    collect_comment_skip_ranges(
        node,
        source.as_bytes(),
        spec,
        None,
        &mut skip_ranges,
        &mut visits,
    )
    .expect("unbudgeted comment walk cannot exceed visit budget");
    render_node_without_ranges(node, source, &mut skip_ranges)
}

pub(super) fn extract_comment_stripped_text_budgeted(
    parsed: &ParsedSource,
    node: Node<'_>,
    target_label: &str,
    budget: &mut ExtractionBudget,
) -> Result<String, ClaimLockError> {
    let mut skip_ranges = Vec::new();
    let mut visits = AstVisitCharger::new(Some(budget), target_label);
    collect_comment_skip_ranges(
        node,
        parsed.source_bytes(),
        parsed.spec(),
        parsed.go_cgo_comments(),
        &mut skip_ranges,
        &mut visits,
    )?;
    let rendered = render_node_without_ranges(node, parsed.source(), &mut skip_ranges);
    budget.charge_bytes(rendered.len(), target_label)?;
    Ok(rendered)
}

fn collect_comment_skip_ranges(
    root: Node<'_>,
    src: &[u8],
    spec: LanguageSpec,
    go_cgo_comments: Option<&HashSet<usize>>,
    ranges: &mut Vec<(usize, usize)>,
    visits: &mut AstVisitCharger<'_>,
) -> Result<(), ClaimLockError> {
    let mut stack = vec![(root, 0usize)];
    while let Some((node, depth)) = stack.pop() {
        visits.tick()?;
        if is_skippable_comment(node, src, spec, go_cgo_comments) {
            ranges.push((node.start_byte(), node.end_byte()));
            continue;
        }
        if depth >= MAX_AST_DEPTH {
            continue;
        }

        let docstring_id = if spec.has_python_docstrings {
            find_python_docstring_id(node, src, spec.comment_kinds)
        } else {
            None
        };

        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            if Some(child.id()) == docstring_id {
                ranges.push((child.start_byte(), child.end_byte()));
                continue;
            }
            stack.push((child, depth + 1));
        }
    }
    Ok(())
}

#[cfg(test)]
fn extract_node_signature(node: Node<'_>, source: &str, spec: LanguageSpec) -> String {
    let mut skip_ranges: Vec<(usize, usize)> = Vec::new();
    let mut visits = AstVisitCharger::new(None, "");
    collect_signature_skip_ranges(
        node,
        source.as_bytes(),
        spec,
        None,
        &mut skip_ranges,
        &mut visits,
    )
    .expect("unbudgeted signature walk cannot exceed visit budget");
    let rendered = render_node_without_ranges(node, source, &mut skip_ranges);
    if spec.id == LanguageId::Go {
        normalize_go_signature_alignment(&rendered)
    } else {
        rendered
    }
}

fn extract_node_signature_budgeted(
    parsed: &ParsedSource,
    node: Node<'_>,
    target_label: &str,
    budget: &mut ExtractionBudget,
) -> Result<String, ClaimLockError> {
    let mut skip_ranges: Vec<(usize, usize)> = Vec::new();
    let mut visits = AstVisitCharger::new(Some(budget), target_label);
    collect_signature_skip_ranges(
        node,
        parsed.source_bytes(),
        parsed.spec(),
        parsed.go_cgo_comments(),
        &mut skip_ranges,
        &mut visits,
    )?;
    let mut rendered = render_node_without_ranges(node, parsed.source(), &mut skip_ranges);
    if parsed.lang_id() == LanguageId::Go {
        rendered = normalize_go_signature_alignment(&rendered);
    }
    budget.charge_bytes(rendered.len(), target_label)?;
    Ok(rendered)
}

/// Collapses `gofmt` column-alignment whitespace runs inside Go `(signature)` snapshots
/// outside leading indentation and string/raw-string/rune literals so adding a longer struct
/// field never produces noisy diffs on unchanged neighbor fields.
fn normalize_go_signature_alignment(rendered: &str) -> String {
    let mut out = String::with_capacity(rendered.len());
    let mut in_raw = false;
    for (line_idx, line) in rendered.split('\n').enumerate() {
        if line_idx > 0 {
            out.push('\n');
        }
        let mut chars = line.chars().peekable();
        if !in_raw {
            while let Some(&ch) = chars.peek() {
                if ch == ' ' || ch == '\t' {
                    out.push(ch);
                    chars.next();
                } else {
                    break;
                }
            }
        }
        let mut quote: Option<char> = None;
        let mut prev_ws = false;
        while let Some(ch) = chars.next() {
            if in_raw {
                out.push(ch);
                if ch == '`' {
                    in_raw = false;
                }
                continue;
            }
            if let Some(q) = quote {
                out.push(ch);
                if ch == '\\'
                    && let Some(esc) = chars.next()
                {
                    out.push(esc);
                } else if ch == q {
                    quote = None;
                }
                continue;
            }
            if ch == '`' {
                prev_ws = false;
                in_raw = true;
                out.push(ch);
            } else if ch == '"' || ch == '\'' {
                prev_ws = false;
                quote = Some(ch);
                out.push(ch);
            } else if ch == ' ' || ch == '\t' {
                if !prev_ws {
                    out.push(' ');
                    prev_ws = true;
                }
            } else {
                prev_ws = false;
                out.push(ch);
            }
        }
    }
    out
}

fn is_token_glue_char(ch: char) -> bool {
    ch.is_alphanumeric() || matches!(ch, '_' | '$')
}

fn trim_trailing_line_break(source: &str, start: usize, mut end: usize) -> usize {
    // Some grammars (e.g. tree-sitter-rust `line_comment`) include the trailing line break
    // inside the comment node. Preserve that terminator so stripping the comment never glues
    // preceding indentation or code onto the following line.
    if end > start && source.as_bytes().get(end - 1) == Some(&b'\n') {
        end -= 1;
        if end > start && source.as_bytes().get(end - 1) == Some(&b'\r') {
            end -= 1;
        }
    }
    end
}

fn render_node_without_ranges(
    node: Node<'_>,
    source: &str,
    skip_ranges: &mut [(usize, usize)],
) -> String {
    let base_start = node.start_byte();
    let base_end = node.end_byte();
    for range in skip_ranges.iter_mut() {
        let clamped_start = range.0.clamp(base_start, base_end);
        let clamped_end =
            trim_trailing_line_break(source, clamped_start, range.1.clamp(base_start, base_end));
        *range = (clamped_start, clamped_end);
    }
    skip_ranges.sort_unstable();

    let merged = merge_ranges(skip_ranges);
    let mut pieces = String::new();
    let mut touched_lines = vec![false];
    let mut cursor = base_start;

    let push_chunk = |chunk: &str, out: &mut String, touched: &mut Vec<bool>| {
        out.push_str(chunk);
        for _ in chunk.bytes().filter(|&b| b == b'\n') {
            touched.push(false);
        }
    };

    for (clamped_start, clamped_end) in merged {
        if clamped_start > cursor
            && let Some(chunk) = source.get(cursor..clamped_start)
        {
            push_chunk(chunk, &mut pieces, &mut touched_lines);
        }
        if clamped_end > clamped_start {
            if let Some(last) = touched_lines.last_mut() {
                *last = true;
            }
            // Prevent inline comment removal (`return/*c*/value`) from gluing adjacent tokens.
            let prev_glue = pieces.chars().next_back().is_some_and(is_token_glue_char);
            let next_glue = clamped_end < base_end
                && source
                    .get(clamped_end..base_end)
                    .and_then(|s| s.chars().next())
                    .is_some_and(is_token_glue_char);
            if prev_glue && next_glue {
                pieces.push(' ');
            }
        }
        cursor = cursor.max(clamped_end);
    }
    if cursor < base_end
        && let Some(chunk) = source.get(cursor..base_end)
    {
        push_chunk(chunk, &mut pieces, &mut touched_lines);
    }

    // Only strip lines that became empty because a skipped range touched them, keeping untouched
    // lines (including blank lines and trailing spaces inside multi-line strings) verbatim.
    let mut cleaned: Vec<String> = Vec::new();
    for (line, touched) in pieces.split('\n').zip(touched_lines) {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if touched {
            let trimmed = line.trim_end();
            if trimmed.trim().is_empty() {
                continue;
            }
            cleaned.push(trimmed.to_owned());
        } else {
            cleaned.push(line.to_owned());
        }
    }

    let start_idx = cleaned
        .iter()
        .position(|line| !line.trim().is_empty())
        .unwrap_or(cleaned.len());
    let end_idx = cleaned
        .iter()
        .rposition(|line| !line.trim().is_empty())
        .map_or(start_idx, |idx| idx + 1);
    dedent_block(&cleaned[start_idx..end_idx].join("\n"))
}

fn collect_signature_skip_ranges(
    root: Node<'_>,
    src: &[u8],
    spec: LanguageSpec,
    go_cgo_comments: Option<&HashSet<usize>>,
    ranges: &mut Vec<(usize, usize)>,
    visits: &mut AstVisitCharger<'_>,
) -> Result<(), ClaimLockError> {
    let mut stack = vec![(root, 0usize, true)];
    while let Some((node, depth, strip_callable_bodies)) = stack.pop() {
        visits.tick()?;
        if is_skippable_comment(node, src, spec, go_cgo_comments) {
            ranges.push((node.start_byte(), node.end_byte()));
            continue;
        }
        if depth >= MAX_AST_DEPTH {
            continue;
        }

        if spec.id == LanguageId::Python
            && let Some(split) = split_py_annotated_doc(node, src, spec.comment_kinds)
        {
            if split.kept_meta.is_empty() {
                ranges.push((node.start_byte(), split.base_type_inner.start_byte()));
                ranges.push((split.base_type_inner.end_byte(), node.end_byte()));
                stack.push((split.base_type_inner, depth + 1, false));
            } else {
                ranges.extend(split.doc_meta_ranges);
                stack.push((split.base_type_raw, depth + 1, false));
                for meta in split.kept_meta {
                    stack.push((meta, depth + 1, false));
                }
            }
            continue;
        }

        if strip_callable_bodies && spec.id == LanguageId::Java && is_java_field_declarator(node) {
            collect_java_field_initializer_skip(node, depth, spec, ranges, &mut stack);
            continue;
        }

        let is_callable = is_callable_with_body(node);
        if strip_callable_bodies
            && is_callable
            && let Some(body) = node.child_by_field_name("body")
        {
            ranges.push((body.start_byte(), body.end_byte()));
            // Still scan non-body children for embedded comments without stripping nested lambdas.
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                if child.id() != body.id() {
                    stack.push((child, depth + 1, false));
                }
            }
            continue;
        }

        let docstring_id = if spec.has_python_docstrings {
            find_python_docstring_id(node, src, spec.comment_kinds)
        } else {
            None
        };
        let parent_kind = (depth > 0)
            .then(|| node.parent().map(|p| p.kind()))
            .flatten();
        let skip_private_children = strip_callable_bodies
            && should_skip_private_class_children(spec.id, node, parent_kind, depth);

        let child_strip_policy = if strip_callable_bodies && !is_callable {
            strip_children_policy(node, spec, depth == 0)
        } else {
            StripChildrenPolicy::None
        };

        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            if Some(child.id()) == docstring_id {
                ranges.push((child.start_byte(), child.end_byte()));
                continue;
            }
            if skip_private_children && is_skipped_private_class_member(spec.id, child, src) {
                ranges.push((child.start_byte(), child.end_byte()));
                continue;
            }
            let child_strip = child_strip_policy.applies_to(child);
            stack.push((child, depth + 1, child_strip));
        }
    }
    Ok(())
}

fn collect_java_field_initializer_skip<'tree>(
    node: Node<'tree>,
    depth: usize,
    spec: LanguageSpec,
    ranges: &mut Vec<(usize, usize)>,
    stack: &mut Vec<(Node<'tree>, usize, bool)>,
) {
    let mut last_kept_end: Option<usize> = None;
    let mut eq_start: Option<usize> = None;
    let mut skip_end: Option<usize> = None;
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == "=" {
            eq_start = Some(child.start_byte());
            skip_end = Some(child.end_byte());
            continue;
        }
        if eq_start.is_some() {
            let child_end = child.end_byte();
            skip_end = Some(skip_end.map_or(child_end, |e| e.max(child_end)));
            continue;
        }
        if !spec.comment_kinds.contains(&child.kind()) {
            last_kept_end = Some(child.end_byte());
        }
        stack.push((child, depth + 1, false));
    }
    if let (Some(eq_s), Some(end)) = (eq_start, skip_end) {
        let start = last_kept_end.unwrap_or(eq_s);
        ranges.push((start, end));
    }
}

fn merge_ranges(sorted: &[(usize, usize)]) -> Vec<(usize, usize)> {
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for &(start, end) in sorted {
        if let Some(last) = merged.last_mut()
            && start <= last.1
        {
            last.1 = last.1.max(end);
            continue;
        }
        merged.push((start, end));
    }
    merged
}

pub(super) fn dedent_block(text: &str) -> String {
    let trimmed = text.trim_end_matches('\n');
    let min_indent = trimmed
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| line.len() - line.trim_start_matches([' ', '\t']).len())
        .min()
        .unwrap_or(0);
    trimmed
        .lines()
        .map(|line| {
            if line
                .as_bytes()
                .get(..min_indent)
                .is_some_and(|prefix| prefix.iter().all(|&b| b == b' ' || b == b'\t'))
            {
                &line[min_indent..]
            } else {
                line
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/treesitter/snapshot.rs"]
mod tests;
