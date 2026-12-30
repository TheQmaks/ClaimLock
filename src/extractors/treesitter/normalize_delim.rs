use tree_sitter::Node;

use crate::extractors::languages::{LanguageId, LanguageSpec, node_text};

pub(super) enum TrailingCommas {
    None,
    One(usize),
    Many(Vec<usize>),
}

impl TrailingCommas {
    fn push(&mut self, id: usize) {
        match *self {
            Self::None => *self = Self::One(id),
            Self::One(first) => *self = Self::Many(vec![first, id]),
            Self::Many(ref mut ids) => ids.push(id),
        }
    }

    pub(super) fn contains(&self, id: usize) -> bool {
        match self {
            Self::None => false,
            Self::One(only) => *only == id,
            Self::Many(ids) => ids.contains(&id),
        }
    }

    fn is_empty(&self) -> bool {
        matches!(self, Self::None)
    }
}

#[derive(Clone, Copy)]
enum DelimToken {
    Empty,
    Comma,
    Closer,
    Opener,
    Other,
}

fn classify_delim_str(text: &str) -> DelimToken {
    match text {
        "" => DelimToken::Empty,
        "," => DelimToken::Comma,
        ")" | "]" | "}" => DelimToken::Closer,
        "[" | "(" | "{" => DelimToken::Opener,
        _ => DelimToken::Other,
    }
}

// Classifies punctuation/whitespace tokens in O(1) without scanning multi-kilobyte composite
// children with UTF-8 validation unless the trimmed slice starts or ends with non-graphic bytes.
fn classify_delim_token(node: Node<'_>, src: &[u8]) -> DelimToken {
    let bytes = src.get(node.start_byte()..node.end_byte()).unwrap_or(b"");
    let trimmed = bytes.trim_ascii();
    if trimmed.is_empty() {
        return DelimToken::Empty;
    }
    if trimmed.len() == 1 && trimmed[0].is_ascii_graphic() {
        return match trimmed[0] {
            b',' => DelimToken::Comma,
            b')' | b']' | b'}' => DelimToken::Closer,
            b'[' | b'(' | b'{' => DelimToken::Opener,
            _ => DelimToken::Other,
        };
    }
    if trimmed.len() >= 2
        && trimmed[0].is_ascii_graphic()
        && trimmed[trimmed.len() - 1].is_ascii_graphic()
    {
        return DelimToken::Other;
    }
    classify_delim_str(node_text(node, src).trim())
}

// Collects direct trailing-comma child IDs in a single O(deg) cursor scan so sibling comments do
// not trigger O(deg^2) `Node::parent()` / `next_sibling()` / `prev_sibling()` walks per comma.
pub(super) fn collect_trailing_commas(
    node: Node<'_>,
    parent_kind: Option<&'static str>,
    src: &[u8],
    spec: LanguageSpec,
) -> TrailingCommas {
    // Preserve commas inside Rust macro token streams (`macro_rules!` matchers/repetitions and
    // macro invocations/expansions), where trailing commas are observable grammar/output tokens.
    if spec.id == LanguageId::Rust
        && matches!(
            node.kind(),
            "token_tree_pattern" | "token_tree" | "token_repetition_pattern" | "token_repetition"
        )
    {
        return TrailingCommas::None;
    }

    let mut prev_allows_trailing = false;
    let mut pending_comma: Option<usize> = None;
    let mut found = TrailingCommas::None;
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if spec.comment_kinds.contains(&child.kind()) {
            continue;
        }
        match classify_delim_token(child, src) {
            DelimToken::Empty => {}
            DelimToken::Comma if !child.is_named() => {
                pending_comma = prev_allows_trailing.then(|| child.id());
                prev_allows_trailing = false;
            }
            DelimToken::Closer => {
                if let Some(id) = pending_comma.take() {
                    found.push(id);
                }
                prev_allows_trailing = true;
            }
            DelimToken::Opener => {
                pending_comma = None;
                prev_allows_trailing = false;
            }
            DelimToken::Comma | DelimToken::Other => {
                pending_comma = None;
                prev_allows_trailing = true;
            }
        }
    }

    if !found.is_empty() && is_single_element_semantic_comma(node, parent_kind, spec) {
        return TrailingCommas::None;
    }
    found
}

// Preserves trailing commas that change type/runtime semantics when only a single element is
// present (Python 1-element tuple/pattern/subscript/generic_type and Rust 1-element tuple
// type/pattern/expr), while keeping 2+-element lists and PEP 695 type parameter lists
// formatter-invariant.
fn is_single_element_semantic_comma(
    parent: Node<'_>,
    parent_kind: Option<&'static str>,
    spec: LanguageSpec,
) -> bool {
    let is_single_tuple = match spec.id {
        LanguageId::Python => {
            matches!(parent.kind(), "tuple" | "tuple_pattern")
                || (parent.kind() == "type_parameter"
                    && (parent_kind == Some("generic_type")
                        || (parent_kind.is_none()
                            && parent
                                .parent()
                                .is_some_and(|gp| gp.kind() == "generic_type"))))
        }
        LanguageId::Rust => matches!(
            parent.kind(),
            "tuple_type" | "tuple_pattern" | "tuple_expression"
        ),
        _ => false,
    };
    if is_single_tuple {
        let mut cursor = parent.walk();
        return parent
            .children(&mut cursor)
            .filter(|c| c.is_named() && !spec.comment_kinds.contains(&c.kind()))
            .take(2)
            .count()
            <= 1;
    }
    if spec.id == LanguageId::Python && parent.kind() == "subscript" {
        let mut cursor = parent.walk();
        return parent
            .children_by_field_name("subscript", &mut cursor)
            .filter(|c| !spec.comment_kinds.contains(&c.kind()))
            .take(2)
            .count()
            <= 1;
    }
    false
}

pub(super) fn is_trailing_comma_in_ctx(
    node: Node<'_>,
    skip_trailing_comma: bool,
    depth: usize,
    src: &[u8],
    spec: LanguageSpec,
) -> bool {
    if depth > 0 {
        return skip_trailing_comma;
    }
    node.parent()
        .is_some_and(|parent| collect_trailing_commas(parent, None, src, spec).contains(node.id()))
}

pub(super) fn is_for_header_semicolon(
    node: Node<'_>,
    parent_kind: Option<&'static str>,
    grandparent_kind: Option<&'static str>,
    depth: usize,
) -> bool {
    if depth == 0 {
        return node.parent().is_some_and(|p| {
            p.kind() == "for_statement"
                || (p.kind() == "empty_statement"
                    && p.parent().is_some_and(|gp| gp.kind() == "for_statement"))
        });
    }
    if parent_kind == Some("for_statement") {
        return true;
    }
    if parent_kind == Some("empty_statement") {
        return if depth >= 2 {
            grandparent_kind == Some("for_statement")
        } else {
            node.parent()
                .and_then(|p| p.parent())
                .is_some_and(|gp| gp.kind() == "for_statement")
        };
    }
    false
}

pub(super) fn unwrap_ts_unary_type_op<'tree>(
    node: Node<'tree>,
    comment_kinds: &[&str],
) -> Option<Node<'tree>> {
    let op = match node.kind() {
        "union_type" => "|",
        "intersection_type" => "&",
        _ => return None,
    };
    let mut saw_leading_op = false;
    let mut only_operand: Option<Node<'tree>> = None;
    let mut cur = node.walk();
    for child in node.children(&mut cur) {
        if comment_kinds.contains(&child.kind()) {
            continue;
        }
        if !child.is_named() && child.kind() == op && only_operand.is_none() && !saw_leading_op {
            saw_leading_op = true;
            continue;
        }
        if child.is_named() && saw_leading_op && only_operand.is_none() {
            only_operand = Some(child);
            continue;
        }
        return None;
    }
    only_operand
}

pub(super) fn ts_leading_type_op_id(
    node: Node<'_>,
    lang_id: LanguageId,
    comment_kinds: &[&str],
) -> Option<usize> {
    if !matches!(
        lang_id,
        LanguageId::TypeScript | LanguageId::Tsx | LanguageId::JavaScript
    ) {
        return None;
    }
    let op = match node.kind() {
        "union_type" => "|",
        "intersection_type" => "&",
        _ => return None,
    };
    let mut cur = node.walk();
    for child in node.children(&mut cur) {
        if comment_kinds.contains(&child.kind()) {
            continue;
        }
        return (!child.is_named() && child.kind() == op).then(|| child.id());
    }
    None
}

use super::normalize_helpers::{
    canonicalize_plain_string, is_atomic_literal_node, is_java_initializer_block,
    is_java_member_container, is_java_private_member, is_jsx_attr_string, is_plain_quote_language,
    strip_outer_quotes,
};
use super::py_signature::is_python_private_class_method;

pub(super) fn try_emit_norm_literal(
    node: Node<'_>,
    lang_id: LanguageId,
    src: &[u8],
    parent_kind: Option<&str>,
    depth: usize,
    out: &mut Vec<String>,
) -> bool {
    if is_jsx_attr_string(node, lang_id, parent_kind, depth)
        && let Some(inner) = strip_outer_quotes(node_text(node, src))
    {
        out.push(format!("(jsx_string {inner:?})"));
        return true;
    }
    if is_plain_quote_language(lang_id)
        && node.kind() == "string"
        && let Some(canon) = canonicalize_plain_string(node_text(node, src))
    {
        out.push(format!("(string {canon})"));
        return true;
    }
    if is_atomic_literal_node(node.kind()) {
        out.push(format!("({} {:?})", node.kind(), node_text(node, src)));
        return true;
    }
    false
}

pub(super) fn should_skip_private_class_children(
    lang_id: LanguageId,
    node: Node<'_>,
    parent_kind: Option<&str>,
    depth: usize,
) -> bool {
    if depth == 0 {
        return false;
    }
    match lang_id {
        LanguageId::Java => is_java_member_container(node.kind()),
        LanguageId::Python => node.kind() == "block" && parent_kind == Some("class_definition"),
        _ => false,
    }
}

pub(super) fn is_skipped_private_class_member(
    lang_id: LanguageId,
    child: Node<'_>,
    src: &[u8],
) -> bool {
    match lang_id {
        LanguageId::Java => is_java_private_member(child, src) || is_java_initializer_block(child),
        LanguageId::Python => is_python_private_class_method(child, src),
        _ => false,
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/treesitter/normalize_delim.rs"]
mod tests;
