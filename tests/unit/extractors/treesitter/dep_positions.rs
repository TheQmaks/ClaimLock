use super::*;
use crate::extractors::languages::{LanguageId, parse_source};

fn find_ident_by_text<'a>(root: Node<'a>, src: &[u8], target: &str) -> Vec<Node<'a>> {
    let mut out = Vec::new();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if matches!(node.kind(), "identifier" | "type_identifier")
            && node_text(node, src).trim() == target
        {
            out.push(node);
        }
        let mut cur = node.walk();
        for child in node.children(&mut cur) {
            stack.push(child);
        }
    }
    out
}

#[test]
fn test_python_match_capture_vs_class_pattern_positions() {
    // Arrange
    let src = "def f(x):\n    match x:\n        case Target(val):\n            return val\n        case alias:\n            return alias\n";
    let tree = parse_source(LanguageId::Python, src).unwrap();

    // Act
    let target_nodes = find_ident_by_text(tree.root_node(), src.as_bytes(), "Target");
    let alias_nodes = find_ident_by_text(tree.root_node(), src.as_bytes(), "alias");

    // Assert
    assert_eq!(target_nodes.len(), 1);
    assert!(!is_non_import_identifier_position(
        target_nodes[0],
        src.as_bytes()
    ));
    assert_eq!(alias_nodes.len(), 2);
    assert!(
        alias_nodes
            .iter()
            .any(|&n| is_non_import_identifier_position(n, src.as_bytes()))
    );
    assert!(
        alias_nodes
            .iter()
            .any(|&n| !is_non_import_identifier_position(n, src.as_bytes()))
    );
}

#[test]
fn test_rust_let_binding_vs_match_arm_pattern_positions() {
    // Arrange
    let src = "fn f(v: E) {\n    let local_bind = 1;\n    match v {\n        UnitVariant => {}\n    }\n}\n";
    let tree = parse_source(LanguageId::Rust, src).unwrap();

    // Act
    let bind_nodes = find_ident_by_text(tree.root_node(), src.as_bytes(), "local_bind");
    let variant_nodes = find_ident_by_text(tree.root_node(), src.as_bytes(), "UnitVariant");

    // Assert
    assert_eq!(bind_nodes.len(), 1);
    assert!(is_non_import_identifier_position(
        bind_nodes[0],
        src.as_bytes()
    ));
    assert_eq!(variant_nodes.len(), 1);
    assert!(!is_non_import_identifier_position(
        variant_nodes[0],
        src.as_bytes()
    ));
}

#[test]
fn test_rust_associated_type_binding_name_excluded_while_rhs_type_kept() {
    // Arrange (Pass 39 #35)
    use crate::extractors::treesitter::{ParsedSource, extract_from_tree_cached};
    use crate::models::SliceKind;

    let src = concat!(
        "use ext::{Item, MyVal};\n",
        "use glob_pkg::*;\n",
        "pub fn prim_iter(_: impl Iterator<Item = i32>) {}\n",
        "pub fn imported_rhs(_: Box<dyn Iterator<Item = MyVal>>) {}\n",
    );
    let parsed = ParsedSource::new(
        LanguageId::Rust,
        src.to_owned(),
        parse_source(LanguageId::Rust, src).unwrap(),
    );

    // Act
    let prim =
        extract_from_tree_cached(&parsed, Some("prim_iter"), SliceKind::Deps, "prim_iter").unwrap();
    let rhs = extract_from_tree_cached(
        &parsed,
        Some("imported_rhs"),
        SliceKind::Deps,
        "imported_rhs",
    )
    .unwrap();

    // Assert: `Item` in `Iterator<Item = ...>` neither emits `ext::Item` nor triggers `glob_pkg::*`,
    // while RHS `MyVal` still emits `import:ext::MyVal`.
    assert_eq!(prim.canonical, "");
    assert_eq!(rhs.canonical, "import:ext::MyVal");
}

#[test]
fn test_dep_positions_pass42_python_global_and_nonlocal_statements_are_non_import_positions() {
    use crate::extractors::treesitter::tests::extract_from_tree;
    use crate::models::SliceKind;

    let py = "\
import x
def outer():
    x = 1
    def inner():
        nonlocal x
def f():
    global x
    return 1
";
    let tree = parse_source(LanguageId::Python, py).unwrap();
    let f_ev = extract_from_tree(
        LanguageId::Python,
        py,
        &tree,
        Some("f"),
        SliceKind::Deps,
        "a.py#f",
    )
    .unwrap();
    let outer_ev = extract_from_tree(
        LanguageId::Python,
        py,
        &tree,
        Some("outer"),
        SliceKind::Deps,
        "a.py#outer",
    )
    .unwrap();
    assert_eq!(f_ev.canonical, "");
    assert_eq!(outer_ev.canonical, "");
}

#[test]
fn test_dep_positions_pass43_go_struct_composite_keys_excluded_while_map_and_slice_keys_kept() {
    use crate::extractors::treesitter::tests::extract_from_tree;
    use crate::models::SliceKind;

    let go = concat!(
        "package p\n",
        "import . \"example.com/dot\"\n",
        "type Config struct { Timeout int }\n",
        "type K int\n",
        "func StructLit() Config { return Config{Timeout: 5} }\n",
        "func NestedSliceLit() []Config { return []Config{{Timeout: 5}} }\n",
        "func StructLitDotVal() Config { return Config{Timeout: DotVal} }\n",
        "func MapLitKey() map[K]int { return map[K]int{DotKey: 1} }\n",
        "func SliceIdxKey() []int { return []int{DotIdx: 1} }\n",
        "func ArrayIdxKey() [4]int { return [4]int{DotIdx: 1} }\n",
        "func MapStructVal() map[string]Config { return map[string]Config{\"a\": {Timeout: 5}} }\n",
        "func MapStructKey() map[Config]int { return map[Config]int{{Timeout: 5}: 1} }\n",
        "func AnonStructLit() any { return struct{ Timeout int }{Timeout: 5} }\n",
    );
    let tree = parse_source(LanguageId::Go, go).unwrap();
    let deps_for = |sel: &str| {
        extract_from_tree(LanguageId::Go, go, &tree, Some(sel), SliceKind::Deps, sel)
            .unwrap()
            .canonical
    };

    for clean in [
        "StructLit",
        "NestedSliceLit",
        "MapStructVal",
        "MapStructKey",
        "AnonStructLit",
    ] {
        assert_eq!(
            deps_for(clean),
            "",
            "{clean} should not falsely retain dot-import"
        );
    }
    for retained in ["StructLitDotVal", "MapLitKey", "SliceIdxKey", "ArrayIdxKey"] {
        assert_eq!(
            deps_for(retained),
            "import:example.com/dot",
            "{retained} must retain dot-import"
        );
    }
}
