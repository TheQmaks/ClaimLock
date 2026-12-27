use super::*;
use crate::extractors::languages::{LanguageId, get_language_spec, parse_source};
use crate::extractors::treesitter::ParsedSource;

fn parse_and_collect(id: LanguageId, src: &str, kind: &str) -> (ParsedSource, TrailingCommas) {
    let spec = get_language_spec(id);
    let tree = parse_source(id, src).expect("parse source");
    let parsed = ParsedSource::new(id, src.to_owned(), tree);
    let mut stack = vec![parsed.root_node()];
    while let Some(node) = stack.pop() {
        if node.kind() == kind {
            let parent_kind = node.parent().map(|p| p.kind());
            let commas = collect_trailing_commas(node, parent_kind, parsed.source_bytes(), spec);
            return (parsed, commas);
        }
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            stack.push(child);
        }
    }
    panic!("missing node kind {kind}");
}

#[test]
fn test_collect_trailing_commas_handles_trailing_sparse_and_comments() {
    let (parsed, trailing) = parse_and_collect(
        LanguageId::JavaScript,
        "const a = [1, /* c1 */ , /* c2 */ ];",
        "array",
    );
    let array_node = parsed
        .root_node()
        .descendant_for_byte_range(10, 35)
        .expect("array node");
    let mut cursor = array_node.walk();
    let comma_ids: Vec<_> = array_node
        .children(&mut cursor)
        .filter(|c| !c.is_named() && node_text(*c, parsed.source_bytes()) == ",")
        .map(|c| c.id())
        .collect();
    assert_eq!(comma_ids.len(), 2);
    assert!(!trailing.contains(comma_ids[0]));
    assert!(!trailing.contains(comma_ids[1]));

    let (parsed_valid, valid) = parse_and_collect(
        LanguageId::JavaScript,
        "const b = [1, /* keep trailing */ ];",
        "array",
    );
    let valid_array = parsed_valid
        .root_node()
        .descendant_for_byte_range(10, 35)
        .expect("array node");
    let mut cursor = valid_array.walk();
    let comma = valid_array
        .children(&mut cursor)
        .find(|c| !c.is_named() && node_text(*c, parsed_valid.source_bytes()) == ",")
        .expect("trailing comma");
    assert!(valid.contains(comma.id()));
}

#[test]
fn test_collect_trailing_commas_preserves_python_single_element_and_rust_macros() {
    let (parsed_py, commas_py) = parse_and_collect(LanguageId::Python, "x = (1,)", "tuple");
    let mut stack = vec![parsed_py.root_node()];
    let mut comma_id = None;
    while let Some(node) = stack.pop() {
        if !node.is_named() && node_text(node, parsed_py.source_bytes()) == "," {
            comma_id = Some(node.id());
            break;
        }
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            stack.push(child);
        }
    }
    assert!(!commas_py.contains(comma_id.expect("tuple comma")));

    let (parsed_rs, commas_rs) = parse_and_collect(LanguageId::Rust, "foo!(a, b,);", "token_tree");
    let mut stack = vec![parsed_rs.root_node()];
    let mut macro_comma_ids = Vec::new();
    while let Some(node) = stack.pop() {
        if !node.is_named() && node_text(node, parsed_rs.source_bytes()) == "," {
            macro_comma_ids.push(node.id());
        }
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            stack.push(child);
        }
    }
    assert_ne!(macro_comma_ids, Vec::<usize>::new());
    assert!(
        macro_comma_ids
            .into_iter()
            .all(|id| !commas_rs.contains(id))
    );
}

#[test]
fn test_is_for_header_semicolon_uses_tracked_ancestors() {
    let tree = parse_source(LanguageId::JavaScript, "for (;;) { x; }").expect("parse");
    let parsed = ParsedSource::new(LanguageId::JavaScript, "for (;;) { x; }".to_owned(), tree);
    let root = parsed.root_node();
    let for_node = root.named_child(0).expect("for_statement");
    let mut semis = Vec::new();
    let mut stack = vec![(root, None::<&'static str>, None::<&'static str>, 0usize)];
    while let Some((node, pk, gk, depth)) = stack.pop() {
        if !node.is_named() && node_text(node, parsed.source_bytes()) == ";" {
            semis.push((
                node.start_byte(),
                is_for_header_semicolon(node, pk, gk, depth),
            ));
        }
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            stack.push((child, Some(node.kind()), pk, depth + 1));
        }
    }
    semis.sort_by_key(|(pos, _)| *pos);
    assert_eq!(semis.len(), 3);
    assert!(semis[0].1, "first empty_statement semicolon in for header");
    assert!(semis[1].1, "second semicolon in for header");
    assert!(!semis[2].1, "statement terminator outside for header");
    assert_eq!(for_node.kind(), "for_statement");
}
