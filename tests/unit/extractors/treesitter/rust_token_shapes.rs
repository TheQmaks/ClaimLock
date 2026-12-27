use super::*;
use crate::extractors::languages::{LanguageId, parse_source};

#[test]
fn test_rust_token_shapes_classify_turbofish_and_struct_literals() {
    let src = "fn f() { run!(foo::<Vec<u8>>(), foo::<Option<T>, Bar>(), S::<u8> { bar: 1 }, if !FLAG {}); }";
    let tree = parse_source(LanguageId::Rust, src).unwrap();
    let mut stack = vec![tree.root_node()];
    let mut call_tt = None;
    while let Some(node) = stack.pop() {
        if node.kind() == "token_tree" && !is_braced_token_tree(node) && call_tt.is_none() {
            call_tt = Some(node);
        }
        let mut cur = node.walk();
        for c in node.children(&mut cur) {
            stack.push(c);
        }
    }
    let tt = call_tt.unwrap();
    let mut cur = tt.walk();
    let toks: Vec<Node<'_>> = tt
        .children(&mut cur)
        .filter(|c| !matches!(c.kind(), "(" | ")" | "line_comment" | "block_comment"))
        .collect();
    let meta = compute_turbofish_meta(&toks, src.as_bytes());
    let foo_positions: Vec<usize> = toks
        .iter()
        .enumerate()
        .filter(|(_, n)| node_text(**n, src.as_bytes()) == "foo")
        .map(|(i, _)| i)
        .collect();
    let s_pos = toks
        .iter()
        .position(|n| node_text(*n, src.as_bytes()) == "S")
        .unwrap();
    assert_eq!(foo_positions.len(), 2);
    assert!(meta.calls[foo_positions[0]]);
    assert!(meta.calls[foo_positions[1]]);
    assert!(meta.struct_starts[s_pos]);
}
