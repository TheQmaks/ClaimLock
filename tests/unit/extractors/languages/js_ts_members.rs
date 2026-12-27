use super::super::{LanguageId, build_cached_symbol_index, parse_source};

#[test]
fn test_js_ts_members_index_class_overloads_fields_interface_and_enum() {
    let src = concat!(
        "export interface I { run(a: string): void; run(a: number): void; prop: number; }\n",
        "export enum E { A = 10, B }\n",
        "export class C { static V = 1; m(x: string): void; m(x: number): void; m(_x: unknown) {} }\n",
    );
    let tree = parse_source(LanguageId::TypeScript, src).unwrap();
    let idx = build_cached_symbol_index(LanguageId::TypeScript, tree.root_node(), src.as_bytes());
    assert!(idx.contains_key("I.run"));
    assert!(idx.contains_key("I.prop"));
    assert!(idx.contains_key("E.A"));
    assert!(idx.contains_key("E.B"));
    assert!(idx.contains_key("C.V"));
    assert!(idx.contains_key("C.m"));
}

#[test]
fn test_js_ts_members_pass45_unquotes_string_member_names_including_dotted() {
    use crate::extractors::languages::js_ts_members::{
        index_class_body, index_enum_body, index_interface_body,
    };
    use crate::extractors::languages::{LanguageId, SymbolScopeId, parse_source};

    let src = concat!(
        "class C {\n",
        "    static \"foo\" = 1;\n",
        "    \"a.b\"() { return 1; }\n",
        "}\n",
        "enum E { \"A\" = 1, \"B\" }\n",
        "interface I { \"prop\": number; \"method\"(x: string): void; }\n",
    );
    let tree = parse_source(LanguageId::TypeScript, src).unwrap();
    let root = tree.root_node();
    let bytes = src.as_bytes();
    let mut idx = crate::extractors::languages::index::CachedSymbolIndex::default();

    let mut cur = root.walk();
    for node in root.named_children(&mut cur) {
        let scope = idx.enter(
            SymbolScopeId::ROOT,
            node.child_by_field_name("name")
                .unwrap()
                .utf8_text(bytes)
                .unwrap(),
        );
        let body = node.child_by_field_name("body").unwrap();
        match node.kind() {
            "class_declaration" => index_class_body(body, bytes, scope, &mut idx, |_| false),
            "enum_declaration" => index_enum_body(body, bytes, scope, &mut idx),
            "interface_declaration" => index_interface_body(body, bytes, scope, &mut idx),
            _ => {}
        }
    }

    assert!(idx.contains_key("C.foo"));
    assert!(!idx.contains_key("C.\"foo\""));
    // Dotted literal member name `"a.b"` is stored as single unquoted segment `"a.b"`, not `a`.`b`.
    assert!(!idx.contains_key("C.a.b"));
    assert!(!idx.contains_key("C.\"a.b\""));
    assert!(idx.selector_paths().iter().any(|p| p == "C.a.b"));
    assert!(idx.contains_key("E.A"));
    assert!(idx.contains_key("E.B"));
    assert!(idx.contains_key("I.prop"));
    assert!(idx.contains_key("I.method"));
}
