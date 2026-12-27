use super::{
    format_formal_parameters, normalize_java_overload_selector,
    normalize_java_overload_selector_qualified,
};
use crate::extractors::languages::{LanguageId, parse_source};
use crate::extractors::treesitter::{ParsedSource, extract_from_tree_cached};
use crate::models::SliceKind;

fn collect_formatted_method_params(src: &str) -> Vec<(String, String)> {
    let tree = parse_source(LanguageId::Java, src).unwrap();
    let mut cursor = tree.walk();
    let mut formatted = Vec::new();
    loop {
        let node = cursor.node();
        if node.kind() == "method_declaration" {
            let name = node
                .child_by_field_name("name")
                .unwrap()
                .utf8_text(src.as_bytes())
                .unwrap();
            let params = node.child_by_field_name("parameters").unwrap();
            formatted.push((
                name.to_owned(),
                format_formal_parameters(params, src.as_bytes(), false),
            ));
        }
        if cursor.goto_first_child() {
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                break;
            }
        }
        if cursor.node() == tree.root_node() {
            break;
        }
    }
    formatted
}

#[test]
fn test_java_pass43_annotated_receiver_parameter_excluded_from_overload_keys() {
    // Arrange (Pass 43 #18): `@TA RecvParam this` is parsed as `formal_parameter` with name `this`
    // by tree-sitter-java, so it must be ignored in overload parameter formatting.
    let src = concat!(
        "import java.lang.annotation.*;\n",
        "@Target(ElementType.TYPE_USE) @interface TA {}\n",
        "class RecvParam {\n",
        "    void m(@TA RecvParam this, int x) {}\n",
        "    void m(RecvParam a, int x) {}\n",
        "    void n(@TA RecvParam this) {}\n",
        "    void plain(RecvParam this, String s) {}\n",
        "}\n",
    );
    let parsed = ParsedSource::new(
        LanguageId::Java,
        src.to_owned(),
        parse_source(LanguageId::Java, src).unwrap(),
    );

    // Act
    let formatted = collect_formatted_method_params(src);
    let sig_of = |sel: &str| {
        extract_from_tree_cached(&parsed, Some(sel), SliceKind::Signature, sel)
            .unwrap()
            .snapshot
            .unwrap()
    };

    // Assert
    assert_eq!(
        formatted,
        vec![
            ("m".to_owned(), "int".to_owned()),
            ("m".to_owned(), "RecvParam,int".to_owned()),
            ("n".to_owned(), String::new()),
            ("plain".to_owned(), "String".to_owned()),
        ]
    );
    assert!(sig_of("RecvParam.m(int)").contains("@TA RecvParam this"));
    assert!(sig_of("RecvParam.m(RecvParam, int)").contains("RecvParam a"));
    assert!(sig_of("RecvParam.n()").contains("n(@TA RecvParam this)"));
    assert!(sig_of("RecvParam.plain(String)").contains("plain(RecvParam this"));
}

#[test]
fn test_java_overload_selector_normalization_simple_and_qualified() {
    assert_eq!(
        normalize_java_overload_selector("Api.m( java.util.List<String>, int[] )").as_deref(),
        Some("Api.m(List,int[])")
    );
    assert_eq!(
        normalize_java_overload_selector_qualified(
            "Api.m( java.util.List<String>, Outer.Inner[] )"
        )
        .as_deref(),
        Some("Api.m(java.util.List,Outer.Inner[])")
    );
    assert_eq!(
        normalize_java_overload_selector("Api.n( )").as_deref(),
        Some("Api.n()")
    );
}
