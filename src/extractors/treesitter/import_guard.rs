use tree_sitter::Node;

use crate::extractors::languages::{LanguageId, MAX_AST_DEPTH, node_text};

pub(super) fn detect_top_level_import_parse_error(
    lang_id: LanguageId,
    root: Node<'_>,
    src: &[u8],
) -> bool {
    if !root.has_error() {
        return false;
    }
    let mut stack: Vec<(Node<'_>, usize, bool, bool)> = Vec::new();
    let mut root_cur = root.walk();
    for child in root.children(&mut root_cur) {
        if child.has_error() {
            stack.push((child, 0, child.is_error(), false));
        }
    }
    while let Some((node, depth, inside_error, in_callable)) = stack.pop() {
        if is_comment_or_string_node(node.kind()) {
            continue;
        }
        if is_import_node_kind(lang_id, node.kind()) {
            return true;
        }
        let is_err = node.is_error();
        if !in_callable
            && is_js_ts_lang(lang_id)
            && is_broken_js_require_node(node, src, inside_error || is_err)
        {
            return true;
        }
        if is_err
            && (looks_like_import_statement(lang_id, node_text(node, src))
                || (lang_id == LanguageId::Rust && is_rust_extern_followed_by_crate_err(node, src)))
        {
            return true;
        }
        if (inside_error || is_err) && is_import_keyword_token(lang_id, node, src) {
            return true;
        }
        if depth >= MAX_AST_DEPTH {
            return true;
        }
        let next_inside_error = inside_error || is_err;
        let next_in_callable = in_callable || is_js_callable_or_class_body(node.kind());
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            stack.push((child, depth + 1, next_inside_error, next_in_callable));
        }
    }
    false
}

const fn is_js_ts_lang(lang_id: LanguageId) -> bool {
    matches!(
        lang_id,
        LanguageId::JavaScript | LanguageId::TypeScript | LanguageId::Tsx
    )
}

fn is_js_callable_or_class_body(kind: &str) -> bool {
    matches!(
        kind,
        "function_declaration"
            | "generator_function_declaration"
            | "function_expression"
            | "generator_function"
            | "arrow_function"
            | "method_definition"
            | "class_body"
    )
}

fn is_broken_js_require_node(node: Node<'_>, src: &[u8], in_error: bool) -> bool {
    if node.kind() == "call_expression"
        && let Some(func) = node.child_by_field_name("function")
        && func.kind() == "identifier"
        && node_text(func, src).trim() == "require"
    {
        return true;
    }
    if matches!(
        node.kind(),
        "function_declaration"
            | "generator_function_declaration"
            | "class_declaration"
            | "abstract_class_declaration"
            | "enum_declaration"
    ) && node
        .child_by_field_name("name")
        .is_some_and(|n| node_text(n, src).trim() == "require")
    {
        return true;
    }
    if node.child_count() != 0
        || node.kind() == "property_identifier"
        || node_text(node, src) != "require"
        || prev_non_comment_sibling(node).is_some_and(|p| p.kind() == ".")
    {
        return false;
    }
    if in_error {
        return next_non_comment_sibling(node).is_none_or(|n| n.kind() != ":");
    }
    is_js_require_decl_binding(node)
}

fn is_js_require_decl_binding(mut node: Node<'_>) -> bool {
    if !matches!(
        node.kind(),
        "identifier" | "shorthand_property_identifier_pattern"
    ) {
        return false;
    }
    for _ in 0..MAX_AST_DEPTH {
        let Some(parent) = node.parent() else {
            return false;
        };
        let id = node.id();
        match parent.kind() {
            "variable_declarator" => {
                return parent
                    .child_by_field_name("name")
                    .is_some_and(|n| n.id() == id);
            }
            "for_in_statement" | "assignment_expression" => {
                return parent
                    .child_by_field_name("left")
                    .is_some_and(|n| n.id() == id);
            }
            "object_pattern"
            | "array_pattern"
            | "rest_pattern"
            | "assignment_pattern"
            | "object_assignment_pattern"
            | "pair_pattern" => node = parent,
            _ => return false,
        }
    }
    false
}

fn is_comment_or_string_node(kind: &str) -> bool {
    matches!(
        kind,
        "comment"
            | "line_comment"
            | "block_comment"
            | "string"
            | "string_literal"
            | "raw_string_literal"
            | "interpreted_string_literal"
            | "template_string"
            | "multiline_string_literal"
    )
}

fn is_python_stmt_start_from(node: Node<'_>, src: &[u8]) -> bool {
    let mut i = node.start_byte();
    while i > 0 && matches!(src[i - 1], b' ' | b'\t') {
        i -= 1;
    }
    i == 0 || matches!(src[i - 1], b'\n' | b'\r' | b';' | b':')
}

fn next_non_comment_sibling(node: Node<'_>) -> Option<Node<'_>> {
    let mut next = node.next_sibling();
    while let Some(sib) = next {
        if matches!(sib.kind(), "comment" | "line_comment" | "block_comment") {
            next = sib.next_sibling();
            continue;
        }
        return Some(sib);
    }
    None
}

fn prev_non_comment_sibling(node: Node<'_>) -> Option<Node<'_>> {
    let mut prev = node.prev_sibling();
    while let Some(sib) = prev {
        if matches!(sib.kind(), "comment" | "line_comment" | "block_comment") {
            prev = sib.prev_sibling();
            continue;
        }
        return Some(sib);
    }
    None
}

fn is_rust_crate_sibling(sib: Node<'_>, src: &[u8]) -> bool {
    let text = trim_leading_slash_comments(node_text(sib, src), true);
    text == "crate" || (sib.is_error() && starts_with_kw_delim(text, "crate", b"/;"))
}

fn is_rust_extern_followed_by_crate_err(err_node: Node<'_>, src: &[u8]) -> bool {
    let text = trim_leading_slash_comments(node_text(err_node, src), true);
    if !starts_with_kw_delim(text, "crate", b"/;") {
        return false;
    }
    prev_non_comment_sibling(err_node).is_some_and(|prev| {
        prev.kind() == "extern_modifier" || node_text(prev, src).trim() == "extern"
    })
}

fn is_rust_extern_crate_token(node: Node<'_>, src: &[u8], text: &str) -> bool {
    if text != "extern" {
        return false;
    }
    if next_non_comment_sibling(node).is_some_and(|sib| is_rust_crate_sibling(sib, src)) {
        return true;
    }
    node.parent()
        .filter(|p| p.kind() == "extern_modifier")
        .and_then(next_non_comment_sibling)
        .is_some_and(|sib| is_rust_crate_sibling(sib, src))
}

fn is_import_keyword_token(lang_id: LanguageId, node: Node<'_>, src: &[u8]) -> bool {
    if node.child_count() != 0 {
        return false;
    }
    let text = node_text(node, src);
    match lang_id {
        LanguageId::Rust => {
            (!node.is_named() && node.kind() == "use")
                || text == "use"
                || is_rust_extern_crate_token(node, src, text)
        }
        LanguageId::Python => {
            (!node.is_named() && node.kind() == "import")
                || text == "import"
                || (((!node.is_named() && node.kind() == "from") || text == "from")
                    && is_python_stmt_start_from(node, src))
        }
        LanguageId::Go => (!node.is_named() && node.kind() == "import") || text == "import",
        LanguageId::Java => {
            (!node.is_named() && matches!(node.kind(), "import" | "package"))
                || matches!(text, "import" | "package")
        }
        LanguageId::TypeScript | LanguageId::Tsx | LanguageId::JavaScript => {
            ((!node.is_named() && node.kind() == "import") || text == "import")
                && node
                    .next_sibling()
                    .is_none_or(|sib| !matches!(sib.kind(), "(" | "." | ":"))
                && node.prev_sibling().is_none_or(|sib| sib.kind() != ".")
        }
    }
}

fn is_import_node_kind(lang_id: LanguageId, kind: &str) -> bool {
    match lang_id {
        LanguageId::Python => matches!(
            kind,
            "import_statement" | "import_from_statement" | "future_import_statement"
        ),
        LanguageId::TypeScript | LanguageId::Tsx | LanguageId::JavaScript => {
            matches!(kind, "import_statement" | "import_alias")
        }
        LanguageId::Go => kind == "import_declaration",
        LanguageId::Java => matches!(kind, "import_declaration" | "package_declaration"),
        LanguageId::Rust => matches!(kind, "use_declaration" | "extern_crate_declaration"),
    }
}

fn starts_with_kw_delim(s: &str, kw: &str, extra_delims: &[u8]) -> bool {
    let Some(rest) = s.strip_prefix(kw) else {
        return false;
    };
    rest.chars().next().is_none_or(|ch| {
        ch.is_whitespace() || (ch.is_ascii() && extra_delims.contains(&(ch as u8)))
    })
}

pub(super) fn skip_block_comment(s: &str, nested: bool) -> Option<&str> {
    let bytes = s.as_bytes();
    if !bytes.starts_with(b"/*") {
        return None;
    }
    let mut i = 2usize;
    let mut depth = 1usize;
    while i + 1 < bytes.len() {
        if nested && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            depth += 1;
            i += 2;
        } else if bytes[i] == b'*' && bytes[i + 1] == b'/' {
            depth -= 1;
            i += 2;
            if depth == 0 {
                return Some(&s[i..]);
            }
        } else {
            i += 1;
        }
    }
    None
}

fn trim_leading_slash_comments(mut s: &str, nested: bool) -> &str {
    loop {
        s = s.trim_start();
        if let Some(rest) = skip_block_comment(s, nested) {
            s = rest;
        } else if let Some(after_line) = s.strip_prefix("//") {
            let Some(nl) = after_line.find('\n') else {
                return "";
            };
            s = &after_line[nl + 1..];
        } else {
            return s;
        }
    }
}

fn trim_leading_hash_comments(mut s: &str) -> &str {
    loop {
        s = s.trim_start();
        if let Some(after_hash) = s.strip_prefix('#') {
            let Some(nl) = after_hash.find('\n') else {
                return "";
            };
            s = &after_hash[nl + 1..];
        } else {
            return s;
        }
    }
}

fn strip_rust_pub_visibility(s: &str) -> &str {
    let Some(rest) = s.strip_prefix("pub") else {
        return s;
    };
    if !rest.starts_with(|c: char| c.is_whitespace() || c == '(' || c == '/') {
        return s;
    }
    let trimmed = trim_leading_slash_comments(rest, true);
    let Some(mut cur) = trimmed.strip_prefix('(') else {
        return trimmed;
    };
    while !cur.is_empty() {
        cur = trim_leading_slash_comments(cur, true);
        if let Some(after_close) = cur.strip_prefix(')') {
            return trim_leading_slash_comments(after_close, true);
        }
        if cur.starts_with("/*") {
            return s;
        }
        let next = cur.find([')', '/']).map_or(cur.len(), |idx| idx.max(1));
        cur = &cur[next..];
    }
    s
}

fn strip_rust_outer_attributes(mut s: &str) -> &str {
    loop {
        s = trim_leading_slash_comments(s, true);
        let Some(after_hash) = s.strip_prefix('#') else {
            return s;
        };
        let after_hash = trim_leading_slash_comments(after_hash, true);
        let Some(rest) = after_hash.strip_prefix('[') else {
            return s;
        };
        let bytes = rest.as_bytes();
        let mut depth = 1usize;
        let mut i = 0usize;
        while i < bytes.len() && depth > 0 {
            match bytes[i] {
                b'[' => depth += 1,
                b']' => depth -= 1,
                b'"' => {
                    i += 1;
                    while i < bytes.len() {
                        if bytes[i] == b'\\' {
                            i += 2;
                            continue;
                        }
                        if bytes[i] == b'"' {
                            break;
                        }
                        i += 1;
                    }
                }
                _ => {}
            }
            i += 1;
        }
        if depth != 0 {
            return s;
        }
        s = &rest[i..];
    }
}

pub(super) fn looks_like_import_statement(lang_id: LanguageId, text: &str) -> bool {
    match lang_id {
        LanguageId::Python => {
            let t = trim_leading_hash_comments(text);
            starts_with_kw_delim(t, "import", b"\\#") || starts_with_kw_delim(t, "from", b".\\#")
        }
        LanguageId::TypeScript | LanguageId::Tsx | LanguageId::JavaScript => {
            let t = trim_leading_slash_comments(text, false);
            starts_with_kw_delim(t, "import", b"{*\"'/")
        }
        LanguageId::Go => {
            let t = trim_leading_slash_comments(text, false);
            starts_with_kw_delim(t, "import", b"(\"`/")
        }
        LanguageId::Rust => {
            let t = strip_rust_outer_attributes(text);
            let stripped = strip_rust_outer_attributes(strip_rust_pub_visibility(t));
            starts_with_kw_delim(stripped, "use", b":{/;")
                || (starts_with_kw_delim(stripped, "extern", b"/")
                    && starts_with_kw_delim(
                        trim_leading_slash_comments(
                            stripped.strip_prefix("extern").unwrap_or(""),
                            true,
                        ),
                        "crate",
                        b"/;",
                    ))
        }
        LanguageId::Java => {
            let t = trim_leading_slash_comments(text, false);
            starts_with_kw_delim(t, "import", b"/;") || starts_with_kw_delim(t, "package", b"/;")
        }
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/treesitter/import_guard.rs"]
mod tests;
