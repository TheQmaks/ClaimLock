use tree_sitter::Node;

use super::{MAX_AST_DEPTH, node_text};

pub(crate) fn java_callable_params_node(node: Node<'_>) -> Option<Node<'_>> {
    node.child_by_field_name("parameters").or_else(|| {
        (node.kind() == "compact_constructor_declaration")
            .then(|| node.parent().and_then(|b| b.parent()))
            .flatten()
            .filter(|r| r.kind() == "record_declaration")
            .and_then(|r| r.child_by_field_name("parameters"))
    })
}

pub(crate) fn format_formal_parameters(
    params_node: Node<'_>,
    src: &[u8],
    keep_qualifier: bool,
) -> String {
    let mut parts = Vec::new();
    let mut cursor = params_node.walk();
    for child in params_node.children(&mut cursor) {
        match child.kind() {
            "formal_parameter" => {
                // Skip annotated unqualified receiver parameters (`@TA Recv this`) that
                // tree-sitter-java parses as `formal_parameter` rather than `receiver_parameter`.
                if child
                    .child_by_field_name("name")
                    .is_some_and(|n| node_text(n, src).trim() == "this")
                {
                    continue;
                }
                if let Some(ty) = child.child_by_field_name("type") {
                    let mut name = simplify_java_type(ty, src, keep_qualifier);
                    // Handle C-style array brackets attached to the parameter declarator (`int x[]`).
                    let mut pcur = child.walk();
                    for sub in child.children(&mut pcur) {
                        if sub.kind() == "dimensions" {
                            name = append_array_dims(name, count_java_array_dimensions(sub).max(1));
                        }
                    }
                    if !name.is_empty() {
                        parts.push(name);
                    }
                }
            }
            "spread_parameter" => {
                let mut pcur = child.walk();
                let mut ty_str = String::new();
                for sub in child.children(&mut pcur) {
                    if !sub.is_named()
                        || matches!(
                            sub.kind(),
                            "modifiers"
                                | "variable_declarator"
                                | "annotation"
                                | "marker_annotation"
                                | "line_comment"
                                | "block_comment"
                        )
                    {
                        continue;
                    }
                    ty_str = simplify_java_type(sub, src, keep_qualifier);
                    if !ty_str.is_empty() {
                        break;
                    }
                }
                if !ty_str.is_empty() {
                    parts.push(format!("{ty_str}..."));
                }
            }
            _ => {}
        }
    }
    parts.join(",")
}

enum SimplifyTask<'tree> {
    Node {
        node: Node<'tree>,
        keep_qualifier: bool,
        depth: usize,
        array_dims: usize,
    },
    Literal {
        text: String,
        array_dims: usize,
    },
    FallbackToken {
        node: Node<'tree>,
        keep_qualifier: bool,
        array_dims: usize,
    },
}

fn simplify_java_type(root: Node<'_>, src: &[u8], keep_qualifier: bool) -> String {
    let mut tasks = vec![SimplifyTask::Node {
        node: root,
        keep_qualifier,
        depth: 0,
        array_dims: 0,
    }];
    let mut steps = 0usize;

    while let Some(task) = tasks.pop() {
        match task {
            SimplifyTask::Literal { text, array_dims } => {
                return append_array_dims(text, array_dims);
            }
            SimplifyTask::FallbackToken {
                node,
                keep_qualifier,
                array_dims,
            } => {
                let token = normalize_java_type_token(node_text(node, src), keep_qualifier);
                if !token.is_empty() || array_dims > 0 {
                    return append_array_dims(token, array_dims);
                }
            }
            SimplifyTask::Node {
                node,
                keep_qualifier,
                depth,
                array_dims,
            } => {
                if depth >= MAX_AST_DEPTH || steps >= MAX_AST_DEPTH {
                    let token = normalize_java_type_token(node_text(node, src), keep_qualifier);
                    return append_array_dims(token, array_dims);
                }
                steps += 1;

                if let Some(done) =
                    step_java_type_node(node, src, keep_qualifier, depth, array_dims, &mut tasks)
                {
                    return done;
                }
            }
        }
    }
    String::new()
}

fn step_java_type_node<'tree>(
    node: Node<'tree>,
    src: &[u8],
    keep_qualifier: bool,
    depth: usize,
    array_dims: usize,
    tasks: &mut Vec<SimplifyTask<'tree>>,
) -> Option<String> {
    match node.kind() {
        "generic_type" | "annotated_type" => {
            let inner = find_unwrapped_java_type_child(node);
            if let Some(child) = inner {
                tasks.push(SimplifyTask::Node {
                    node: child,
                    keep_qualifier,
                    depth: depth + 1,
                    array_dims,
                });
                None
            } else if array_dims > 0 {
                Some(append_array_dims(String::new(), array_dims))
            } else {
                None
            }
        }
        "array_type" => {
            let dims = node
                .child_by_field_name("dimensions")
                .map_or(1, |d| count_java_array_dimensions(d).max(1));
            let next_dims = array_dims.saturating_add(dims);
            if let Some(elem) = node.child_by_field_name("element") {
                tasks.push(SimplifyTask::Node {
                    node: elem,
                    keep_qualifier,
                    depth: depth + 1,
                    array_dims: next_dims,
                });
                None
            } else {
                Some(append_array_dims(String::new(), next_dims))
            }
        }
        "scoped_type_identifier" if !keep_qualifier => {
            push_scoped_type_tasks(node, src, depth, array_dims, tasks);
            None
        }
        "scoped_type_identifier" => {
            let qualified = collect_qualified_java_type(node, src)
                .unwrap_or_else(|| normalize_java_type_token(node_text(node, src), true));
            if !qualified.is_empty() || array_dims > 0 {
                Some(append_array_dims(qualified, array_dims))
            } else {
                None
            }
        }
        _ => {
            let token = normalize_java_type_token(node_text(node, src), keep_qualifier);
            if !token.is_empty() || array_dims > 0 {
                Some(append_array_dims(token, array_dims))
            } else {
                None
            }
        }
    }
}

pub(crate) fn is_java_type_trivia(kind: &str) -> bool {
    matches!(
        kind,
        "line_comment" | "block_comment" | "annotation" | "marker_annotation"
    )
}

pub(crate) fn count_java_array_dimensions(dims_node: Node<'_>) -> usize {
    let mut cursor = dims_node.walk();
    dims_node
        .children(&mut cursor)
        .filter(|c| c.kind() == "[")
        .count()
}

fn push_reversed_children<'tree>(
    node: Node<'tree>,
    d: usize,
    skip: impl Fn(&str) -> bool,
    stack: &mut Vec<(Node<'tree>, usize)>,
) {
    let start = stack.len();
    let mut cur = node.walk();
    stack.extend(
        node.named_children(&mut cur)
            .filter(|c| !skip(c.kind()))
            .map(|c| (c, d + 1)),
    );
    stack[start..].reverse();
}

fn find_unwrapped_java_type_child(node: Node<'_>) -> Option<Node<'_>> {
    if !matches!(node.kind(), "generic_type" | "annotated_type") {
        return None;
    }
    let mut cursor = node.walk();
    node.named_children(&mut cursor)
        .find(|c| !is_java_type_trivia(c.kind()) && c.kind() != "type_arguments")
}

pub(super) fn collect_java_dotted_segs(
    root: Node<'_>,
    src: &[u8],
    allow_types: bool,
) -> (Option<String>, bool) {
    let (mut segs, mut stack) = (Vec::new(), vec![(root, 0usize)]);
    while let Some((node, d)) = stack.pop() {
        if d >= MAX_AST_DEPTH {
            return (None, true);
        }
        match node.kind() {
            "scoped_identifier" => push_reversed_children(
                node,
                d,
                |k| matches!(k, "line_comment" | "block_comment"),
                &mut stack,
            ),
            "scoped_type_identifier" | "generic_type" | "annotated_type" if allow_types => {
                push_reversed_children(
                    node,
                    d,
                    |k| is_java_type_trivia(k) || k == "type_arguments",
                    &mut stack,
                );
            }
            "identifier" | "type_identifier" if allow_types || node.kind() == "identifier" => {
                let t = node_text(node, src).trim();
                if !t.is_empty() {
                    segs.push(t);
                }
            }
            _ => return (None, false),
        }
    }
    ((!segs.is_empty()).then(|| segs.join(".")), false)
}

fn collect_qualified_java_type(root: Node<'_>, src: &[u8]) -> Option<String> {
    collect_java_dotted_segs(root, src, true).0
}

fn push_scoped_type_tasks<'tree>(
    node: Node<'tree>,
    src: &[u8],
    depth: usize,
    array_dims: usize,
    tasks: &mut Vec<SimplifyTask<'tree>>,
) {
    let mut cursor = node.walk();
    let children: Vec<Node<'tree>> = node.children(&mut cursor).collect();
    let mut generic_candidates = Vec::new();
    let mut ident_fallback: Option<String> = None;
    // Scan right-to-left so a rightmost `type_identifier` wins without descending into
    // shadowed left-hand `generic_type` qualifiers (e.g. `Outer<A>.Inner<B>`).
    for &child in children.iter().rev() {
        if child.kind() == "type_identifier" {
            let text = node_text(child, src).trim();
            if !text.is_empty() {
                ident_fallback = Some(text.to_owned());
            }
            break;
        }
        if child.kind() == "generic_type" {
            generic_candidates.push(child);
        }
    }
    if let Some(text) = ident_fallback {
        tasks.push(SimplifyTask::Literal { text, array_dims });
    } else {
        tasks.push(SimplifyTask::FallbackToken {
            node,
            keep_qualifier: false,
            array_dims,
        });
    }
    for child in generic_candidates.into_iter().rev() {
        tasks.push(SimplifyTask::Node {
            node: child,
            keep_qualifier: false,
            depth: depth + 1,
            array_dims,
        });
    }
}

fn append_array_dims(mut base: String, array_dims: usize) -> String {
    for _ in 0..array_dims {
        base.push_str("[]");
    }
    base
}

/// Normalizes a user-supplied Java selector with parameter lists so whitespace, generics,
/// and package prefixes inside `(...)` match the canonical indexed overload key.
pub(crate) fn normalize_java_overload_selector(selector: &str) -> Option<String> {
    normalize_java_overload_selector_inner(selector, false)
}

/// Normalizes a user-supplied Java selector preserving package/enclosing-class qualifiers
/// (while still erasing whitespace and generics) to disambiguate same-simple-name types.
pub(crate) fn normalize_java_overload_selector_qualified(selector: &str) -> Option<String> {
    normalize_java_overload_selector_inner(selector, true)
}

fn normalize_java_overload_selector_inner(selector: &str, keep_qualifier: bool) -> Option<String> {
    let (open, close) = (selector.find('(')?, selector.rfind(')')?);
    if close < open || close + 1 != selector.len() {
        return None;
    }
    let (head, inner) = (selector[..open].trim(), selector[open + 1..close].trim());
    if inner.is_empty() {
        return Some(format!("{head}()"));
    }
    let mut normalized_params = Vec::new();
    for raw_param in split_top_level_commas(inner) {
        let norm = normalize_java_type_token(raw_param, keep_qualifier);
        if norm.is_empty() {
            return None;
        }
        normalized_params.push(norm);
    }
    Some(format!("{head}({})", normalized_params.join(",")))
}

fn split_top_level_commas(input: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let (mut angle_depth, mut start) = (0usize, 0usize);
    for (idx, ch) in input.char_indices() {
        match ch {
            '<' => angle_depth += 1,
            '>' => angle_depth = angle_depth.saturating_sub(1),
            ',' if angle_depth == 0 => {
                parts.push(&input[start..idx]);
                start = idx + 1;
            }
            _ => {}
        }
    }
    parts.push(&input[start..]);
    parts
}

fn normalize_java_type_token(raw: &str, keep_qualifier: bool) -> String {
    let compact: String = strip_angle_generics(raw)
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    let (mut base, is_varargs) = compact
        .strip_suffix("...")
        .map_or((compact.as_str(), false), |rest| (rest, true));
    let mut array_dims = 0usize;
    while let Some(rest) = base.strip_suffix("[]") {
        array_dims += 1;
        base = rest;
    }
    let base_name = if keep_qualifier {
        base
    } else {
        base.rsplit('.').next().unwrap_or(base)
    };
    let mut out = append_array_dims(base_name.to_owned(), array_dims);
    if is_varargs {
        out.push_str("...");
    }
    out
}

pub(crate) fn strip_angle_generics(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut depth = 0usize;
    for ch in raw.chars() {
        match ch {
            '<' => depth += 1,
            '>' => depth = depth.saturating_sub(1),
            _ if depth == 0 => out.push(ch),
            _ => {}
        }
    }
    out
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/languages/java_params.rs"]
mod tests;
