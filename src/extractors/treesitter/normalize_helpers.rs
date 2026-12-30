use std::collections::HashSet;

use tree_sitter::Node;

use crate::extractors::languages::{LanguageId, LanguageSpec, MAX_AST_DEPTH, node_text};

use super::import_guard::skip_block_comment;
use super::{is_go_compiler_directive, is_js_ts_language};

#[derive(Debug, Clone)]
pub(super) enum NormFragment {
    Plain(String),
    WithIota(Vec<String>),
}

impl NormFragment {
    pub(super) fn from_tokens(tokens: &[String], iota_positions: &[usize]) -> Self {
        if iota_positions.is_empty() {
            return Self::Plain(tokens.join(" "));
        }
        let mut parts = Vec::with_capacity(iota_positions.len() + 1);
        let mut start = 0usize;
        for &pos in iota_positions {
            parts.push(tokens[start..pos].join(" "));
            start = pos + 1;
        }
        parts.push(tokens[start..].join(" "));
        Self::WithIota(parts)
    }

    pub(super) fn rendered_len(&self, go_iota_index: Option<usize>) -> usize {
        match self {
            Self::Plain(s) => s.len(),
            Self::WithIota(parts) => {
                let marker_len = go_iota_index.map_or(4, |idx| format!("(iota {idx})").len());
                let parts_len: usize = parts.iter().map(String::len).sum();
                parts_len
                    .saturating_add(parts.len().saturating_sub(1).saturating_mul(marker_len + 2))
            }
        }
    }

    pub(super) fn render(&self, go_iota_index: Option<usize>) -> String {
        match self {
            Self::Plain(s) => s.clone(),
            Self::WithIota(parts) => {
                let marker =
                    go_iota_index.map_or_else(|| "iota".to_owned(), |idx| format!("(iota {idx})"));
                let mut out = String::with_capacity(self.rendered_len(go_iota_index));
                for (idx, part) in parts.iter().enumerate() {
                    if idx > 0 {
                        if !out.is_empty() {
                            out.push(' ');
                        }
                        out.push_str(&marker);
                    }
                    if !part.is_empty() {
                        if !out.is_empty() {
                            out.push(' ');
                        }
                        out.push_str(part);
                    }
                }
                out
            }
        }
    }
}

// Captures the verbatim Python 3.8+ f-string/t-string debug specifier prefix
// (`f"{x = }"`, `f"{ x = :.2f}"`), where whitespace around the expression and `=` is
// included in runtime output.
pub(super) fn python_debug_interpolation_prefix<'a>(
    node: Node<'_>,
    src: &'a [u8],
) -> Option<&'a str> {
    let mut open_end = None;
    let mut seen_eq = false;
    let mut prefix_end = None;
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if open_end.is_none() && !child.is_named() && child.kind() == "{" {
            open_end = Some(child.end_byte());
            continue;
        }
        if !seen_eq {
            if !child.is_named() && child.kind() == "=" {
                seen_eq = true;
            }
            continue;
        }
        if matches!(child.kind(), "type_conversion" | "format_specifier" | "}") {
            prefix_end = Some(child.start_byte());
            break;
        }
    }
    if !seen_eq {
        return None;
    }
    let start = open_end?;
    let end = prefix_end.unwrap_or_else(|| node.end_byte());
    (end >= start)
        .then(|| src.get(start..end))
        .flatten()
        .and_then(|b| std::str::from_utf8(b).ok())
}

// Strips whitespace, `//` line comments, and nested `/* ... */` block comments from a Rust
// `macro_rules!` hidden repetition-separator gap while preserving string, raw/byte/c-string,
// and char literals verbatim so `//` or `/*` inside literal separators is never truncated.
pub(super) fn strip_rust_macro_sep_trivia(gap: &str) -> String {
    let bytes = gap.as_bytes();
    let mut out = String::with_capacity(gap.len());
    let mut i = 0usize;
    while i < bytes.len() {
        let rest = &gap[i..];
        if let Some(ch) = rest.chars().next()
            && ch.is_whitespace()
        {
            i += ch.len_utf8();
            continue;
        }
        if rest.starts_with("//") {
            match rest.find('\n') {
                Some(nl) => i += nl + 1,
                None => break,
            }
            continue;
        }
        if let Some(after) = skip_block_comment(rest, true) {
            i = gap.len() - after.len();
            continue;
        }
        if let Some(lit_len) = rust_raw_string_len(rest)
            .or_else(|| rust_quoted_string_len(rest))
            .or_else(|| rust_char_literal_len(rest))
        {
            out.push_str(&rest[..lit_len]);
            i += lit_len;
            continue;
        }
        let Some(ch) = rest.chars().next() else {
            break;
        };
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn rust_raw_string_len(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut i = match bytes {
        [b'b' | b'c', b'r', ..] => 2,
        [b'r', ..] => 1,
        _ => return None,
    };
    let mut hashes = 0usize;
    while bytes.get(i) == Some(&b'#') {
        hashes += 1;
        i += 1;
    }
    if bytes.get(i) != Some(&b'"') {
        return None;
    }
    i += 1;
    while i < bytes.len() {
        if bytes[i] == b'"' {
            let close_end = i + 1 + hashes;
            if close_end <= bytes.len() && bytes[i + 1..close_end].iter().all(|&b| b == b'#') {
                return Some(close_end);
            }
        }
        i += 1;
    }
    Some(bytes.len())
}

fn rust_quoted_string_len(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut i = match bytes {
        [b'b' | b'c', b'"', ..] => 2,
        [b'"', ..] => 1,
        _ => return None,
    };
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i = (i + 2).min(bytes.len()),
            b'"' => return Some(i + 1),
            _ => i += 1,
        }
    }
    Some(bytes.len())
}

fn rust_char_literal_len(s: &str) -> Option<usize> {
    let start = if s.starts_with("b'") {
        2
    } else if s.starts_with('\'') {
        1
    } else {
        return None;
    };
    let mut chars = s[start..].char_indices();
    match chars.next()? {
        (_, '\\') => {
            // Skip the escaped character itself so `'\''` does not terminate early.
            chars.next()?;
            for (off, ch) in chars {
                if ch == '\'' {
                    return Some(start + off + 1);
                }
                if ch == '\n' {
                    return None;
                }
            }
            None
        }
        (_, '\'' | '\n') => None,
        _ => match chars.next() {
            Some((off, '\'')) => Some(start + off + 1),
            _ => None,
        },
    }
}

fn is_java_field_decl_container(node: Node<'_>) -> bool {
    node.kind() == "field_declaration"
        || (node.kind() == "local_variable_declaration"
            && node.parent().is_some_and(|gp| gp.kind() == "program"))
}

pub(super) fn is_java_field_declarator(node: Node<'_>) -> bool {
    node.kind() == "variable_declarator" && node.parent().is_some_and(is_java_field_decl_container)
}

pub(super) fn is_java_member_container(kind: &str) -> bool {
    matches!(
        kind,
        "class_body" | "enum_body_declarations" | "interface_body" | "annotation_type_body"
    )
}

pub(super) fn is_java_private_member(node: Node<'_>, src: &[u8]) -> bool {
    if !matches!(
        node.kind(),
        "method_declaration"
            | "constructor_declaration"
            | "compact_constructor_declaration"
            | "field_declaration"
            | "class_declaration"
            | "interface_declaration"
            | "enum_declaration"
            | "record_declaration"
            | "annotation_type_declaration"
    ) {
        return false;
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == "modifiers" {
            let mut mcur = child.walk();
            for mod_child in child.children(&mut mcur) {
                if !mod_child.is_named() && node_text(mod_child, src).trim() == "private" {
                    return true;
                }
            }
        }
    }
    false
}

pub(super) fn is_java_initializer_block(node: Node<'_>) -> bool {
    matches!(node.kind(), "static_initializer" | "block")
}

pub(super) fn is_atomic_literal_node(kind: &str) -> bool {
    matches!(
        kind,
        "string_literal"
            | "raw_string_literal"
            | "interpreted_string_literal"
            | "string_content"
            | "char_literal"
            | "rune_literal"
            | "character_literal"
    )
}

pub(super) fn is_whitespace_sensitive_leaf(kind: &str) -> bool {
    matches!(
        kind,
        "string_fragment"
            | "multiline_string_fragment"
            | "interpreted_string_literal_content"
            | "raw_string_literal_content"
            | "char_literal"
            | "rune_literal"
            | "character_literal"
            | "escape_sequence"
            | "regex_pattern"
    )
}

pub(super) fn is_callable_with_body(node: Node<'_>) -> bool {
    matches!(
        node.kind(),
        "function_definition"
            | "function_declaration"
            | "generator_function_declaration"
            | "generator_function"
            | "method_definition"
            | "arrow_function"
            | "function_expression"
            | "method_declaration"
            | "constructor_declaration"
            | "compact_constructor_declaration"
            | "function_item"
    )
}

#[derive(Clone, Copy)]
pub(super) enum StripChildrenPolicy {
    None,
    All,
    OnlyId(usize),
    EitherId(usize, usize),
    KindVarDeclarator,
    ContainerBodyOrKind(Option<usize>),
}

impl StripChildrenPolicy {
    pub(super) fn applies_to(self, child: Node<'_>) -> bool {
        match self {
            Self::None => false,
            Self::All => true,
            Self::OnlyId(id) => child.id() == id,
            Self::EitherId(a, b) => child.id() == a || child.id() == b,
            Self::KindVarDeclarator => child.kind() == "variable_declarator",
            Self::ContainerBodyOrKind(body_id) => {
                body_id == Some(child.id())
                    || matches!(
                        child.kind(),
                        "class_body"
                            | "interface_body"
                            | "enum_body"
                            | "enum_body_declarations"
                            | "annotation_type_body"
                            | "declaration_list"
                            | "statement_block"
                            | "block"
                            | "module"
                            | "internal_module"
                            | "export_statement"
                            | "function_declaration"
                            | "class_declaration"
                            | "abstract_class_declaration"
                            | "lexical_declaration"
                            | "variable_declaration"
                    )
            }
        }
    }
}

fn strip_only_field(parent: Node<'_>, field: &str) -> StripChildrenPolicy {
    parent
        .child_by_field_name(field)
        .map_or(StripChildrenPolicy::None, |n| {
            StripChildrenPolicy::OnlyId(n.id())
        })
}

// Controls which AST child positions inherit `(signature)` callable body stripping.
// Computed once per parent in O(deg(parent)) so per-child checks are O(1).
pub(super) fn strip_children_policy(
    parent: Node<'_>,
    spec: LanguageSpec,
    is_root: bool,
) -> StripChildrenPolicy {
    match parent.kind() {
        "module"
        | "program"
        | "source_file"
        | "class_body"
        | "interface_body"
        | "enum_body"
        | "enum_body_declarations"
        | "annotation_type_body"
        | "declaration_list"
        | "block"
        | "statement_block" => StripChildrenPolicy::All,
        "decorated_definition" => strip_only_field(parent, "definition"),
        "export_statement" => match (
            parent.child_by_field_name("declaration"),
            parent.child_by_field_name("value"),
        ) {
            (Some(a), Some(b)) => StripChildrenPolicy::EitherId(a.id(), b.id()),
            (Some(a), None) | (None, Some(a)) => StripChildrenPolicy::OnlyId(a.id()),
            (None, None) => StripChildrenPolicy::None,
        },
        "lexical_declaration" | "variable_declaration" => StripChildrenPolicy::KindVarDeclarator,
        "field_declaration" | "local_variable_declaration"
            if spec.id == LanguageId::Java && is_java_field_decl_container(parent) =>
        {
            StripChildrenPolicy::KindVarDeclarator
        }
        "variable_declarator" if is_js_ts_language(spec.id) => strip_only_field(parent, "value"),
        // Tree-sitter-typescript parses `using` / `await using` callable bindings as root
        // `assignment_expression` nodes (`left` = binding name, `right` = callable RHS).
        "assignment_expression" if is_js_ts_language(spec.id) && is_root => {
            strip_only_field(parent, "right")
        }
        "public_field_definition" | "field_definition" => strip_only_field(parent, "value"),
        "parenthesized_expression"
        | "as_expression"
        | "satisfies_expression"
        | "non_null_expression"
        | "type_assertion"
            if is_js_ts_language(spec.id) =>
        {
            let mut cur = parent.walk();
            let mut iter = parent
                .named_children(&mut cur)
                .filter(|c| !spec.comment_kinds.contains(&c.kind()));
            let child = if parent.kind() == "type_assertion" {
                iter.last()
            } else {
                iter.next()
            };
            child.map_or(StripChildrenPolicy::None, |n| {
                StripChildrenPolicy::OnlyId(n.id())
            })
        }
        "class_definition"
        | "class_declaration"
        | "abstract_class_declaration"
        | "class"
        | "interface_declaration"
        | "enum_declaration"
        | "enum_constant"
        | "record_declaration"
        | "annotation_type_declaration"
        | "impl_item"
        | "trait_item"
        | "mod_item"
        | "internal_module"
        | "ambient_declaration" => StripChildrenPolicy::ContainerBodyOrKind(
            parent.child_by_field_name("body").map(|n| n.id()),
        ),
        _ => StripChildrenPolicy::None,
    }
}

pub(super) fn is_plain_quote_language(id: LanguageId) -> bool {
    matches!(
        id,
        LanguageId::Python | LanguageId::TypeScript | LanguageId::Tsx | LanguageId::JavaScript
    )
}

pub(super) fn find_python_docstring_id(
    node: Node<'_>,
    src: &[u8],
    comment_kinds: &[&str],
) -> Option<usize> {
    let is_docstring_container = node.kind() == "module"
        || (node.kind() == "block"
            && node
                .parent()
                .is_some_and(|p| matches!(p.kind(), "function_definition" | "class_definition")));
    if !is_docstring_container {
        return None;
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if comment_kinds.contains(&child.kind()) || !child.is_named() {
            continue;
        }
        if child.kind() == "expression_statement" {
            let mut inner = child.walk();
            let mut iter = child
                .children(&mut inner)
                .filter(|c| c.is_named() && !comment_kinds.contains(&c.kind()));
            if let Some(expr) = iter.next()
                && iter.next().is_none()
                && is_python_docstring_expr(expr, src, comment_kinds)
            {
                return Some(child.id());
            }
        }
        // Only the first executable statement in a module/class/function can be a docstring.
        break;
    }
    None
}

pub(super) fn is_python_docstring_expr(
    mut expr: Node<'_>,
    src: &[u8],
    comment_kinds: &[&str],
) -> bool {
    let mut unwrap_depth = 0;
    while expr.kind() == "parenthesized_expression" {
        if unwrap_depth >= MAX_AST_DEPTH {
            return false;
        }
        let mut cursor = expr.walk();
        let mut inner = expr
            .children(&mut cursor)
            .filter(|c| c.is_named() && !comment_kinds.contains(&c.kind()));
        let Some(only) = inner.next() else {
            return false;
        };
        if inner.next().is_some() {
            return false;
        }
        expr = only;
        unwrap_depth += 1;
    }
    match expr.kind() {
        "string" => is_python_docstring_string(expr, src),
        "concatenated_string" => {
            let mut has_part = false;
            let mut cursor = expr.walk();
            for child in expr.children(&mut cursor) {
                if !child.is_named() || comment_kinds.contains(&child.kind()) {
                    continue;
                }
                if !is_python_docstring_string(child, src) {
                    return false;
                }
                has_part = true;
            }
            has_part
        }
        _ => false,
    }
}

fn is_python_docstring_string(node: Node<'_>, src: &[u8]) -> bool {
    if node.kind() != "string" {
        return false;
    }
    let mut start_text: Option<&str> = None;
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == "interpolation" {
            return false;
        }
        if start_text.is_none() && child.kind() == "string_start" {
            start_text = Some(node_text(child, src));
        }
    }
    let raw = start_text
        .unwrap_or_else(|| node_text(node, src))
        .trim_start();
    let Some(quote_idx) = raw.find(['"', '\'']) else {
        return false;
    };
    raw[..quote_idx]
        .bytes()
        .all(|b| matches!(b, b'r' | b'R' | b'u' | b'U'))
}

// Normalizes JSX/TSX text nodes using React/Babel/TypeScript line-trimming rules so single-line
// spaces and literal punctuation (e.g. `<div>;</div>`, `<span> </span>`) are preserved while
// multi-line indentation formatting remains invariant.
pub(super) fn normalize_jsx_text(raw: &str) -> Option<String> {
    if !raw.contains(['\n', '\r']) {
        return (!raw.is_empty()).then(|| raw.to_owned());
    }
    let mut lines = Vec::new();
    let mut rest = raw;
    while let Some(idx) = rest.find(['\n', '\r']) {
        lines.push(&rest[..idx]);
        rest = if rest.as_bytes()[idx] == b'\r' && rest.as_bytes().get(idx + 1) == Some(&b'\n') {
            &rest[idx + 2..]
        } else {
            &rest[idx + 1..]
        };
    }
    lines.push(rest);

    let last_idx = lines.len() - 1;
    let mut out = String::new();
    for (i, line) in lines.into_iter().enumerate() {
        let trimmed = match (i == 0, i == last_idx) {
            (true, false) => line.trim_end_matches([' ', '\t']),
            (false, true) => line.trim_start_matches([' ', '\t']),
            (false, false) => line.trim_matches([' ', '\t']),
            (true, true) => line,
        };
        if trimmed.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(trimmed);
    }
    (!out.is_empty()).then_some(out)
}

/// Canonicalizes single- and double-quoted plain string literals to double-quoted form.
/// Returns `None` for prefixed strings (e.g. Python `f"..."`, `r"..."`, `b"..."`) or triple quotes.
pub(super) fn canonicalize_plain_string(raw: &str) -> Option<String> {
    if raw.len() < 2 {
        return None;
    }
    if raw.starts_with("\"\"\"") || raw.starts_with("'''") {
        return None;
    }
    let quote = if raw.starts_with('"') && raw.ends_with('"') {
        '"'
    } else if raw.starts_with('\'') && raw.ends_with('\'') {
        '\''
    } else {
        return None;
    };

    let inner = &raw[1..raw.len() - 1];
    let mut out = String::with_capacity(raw.len() + 2);
    out.push('"');
    let mut chars = inner.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('\'') => out.push('\''),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else if ch == '"' && quote == '\'' {
            out.push_str("\\\"");
        } else {
            out.push(ch);
        }
    }
    out.push('"');
    Some(out)
}

pub(super) fn is_jsx_attr_string(
    node: Node<'_>,
    lang_id: LanguageId,
    parent_kind: Option<&str>,
    depth: usize,
) -> bool {
    let in_jsx_attr = if depth > 0 {
        parent_kind == Some("jsx_attribute")
    } else {
        node.parent().is_some_and(|p| p.kind() == "jsx_attribute")
    };
    is_js_ts_language(lang_id) && node.kind() == "string" && in_jsx_attr
}

pub(super) fn strip_outer_quotes(raw: &str) -> Option<&str> {
    (raw.len() >= 2
        && ((raw.starts_with('"') && raw.ends_with('"'))
            || (raw.starts_with('\'') && raw.ends_with('\''))))
    .then(|| &raw[1..raw.len() - 1])
}

pub(super) fn emit_go_comment_token(
    node: Node<'_>,
    lang_id: LanguageId,
    src: &[u8],
    go_cgo_comments: Option<&HashSet<usize>>,
    out: &mut Vec<String>,
) {
    if lang_id != LanguageId::Go {
        return;
    }
    let text = node_text(node, src);
    if go_cgo_comments.is_some_and(|ids| ids.contains(&node.id())) {
        out.push(format!("(go_cgo_preamble {:?})", text.trim()));
    } else if is_go_compiler_directive(text) {
        out.push(format!("(go_directive {:?})", text.trim()));
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/treesitter/normalize_helpers.rs"]
mod tests;
