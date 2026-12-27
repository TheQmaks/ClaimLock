use super::super::{LanguageId, build_cached_symbol_index, parse_source};

#[test]
fn test_python_rebindings_clauses_as_pattern_and_for_loop() {
    let src = concat!(
        "class Target:\n",
        "    attr = 1\n",
        "class C:\n",
        "    for Target in []:\n",
        "        pass\n",
        "    Target.attr = 2\n",
    );
    let tree = parse_source(LanguageId::Python, src).unwrap();
    let idx = build_cached_symbol_index(LanguageId::Python, tree.root_node(), src.as_bytes());
    assert_eq!(idx.get("Target.attr").unwrap().len(), 2);
}
