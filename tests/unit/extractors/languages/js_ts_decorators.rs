use super::*;
use crate::extractors::languages::{LanguageId, parse_source};

#[test]
fn test_js_ts_decorators_detect_type_export_specifiers_and_param_decorators() {
    let src = concat!(
        "export type { Foo as default };\n",
        "export { type Bar as default, Baz as other };\n",
        "class C {\n",
        "    @mdec\n",
        "    m(@pdec(x) p: number, q: string) {}\n",
        "}\n",
    );
    let tree = parse_source(LanguageId::TypeScript, src).unwrap();
    let root = tree.root_node();

    let mut specs = Vec::new();
    let mut methods = Vec::new();
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        match n.kind() {
            "export_specifier" => specs.push(n),
            "method_definition" => methods.push(n),
            _ => {}
        }
        let start = stack.len();
        let mut cur = n.walk();
        stack.extend(n.children(&mut cur));
        stack[start..].reverse();
    }

    assert_eq!(specs.len(), 3);
    assert!(is_ts_type_only_export_specifier(specs[0]));
    assert!(is_ts_type_only_export_specifier(specs[1]));
    assert!(!is_ts_type_only_export_specifier(specs[2]));

    assert_eq!(methods.len(), 1);
    let params = methods[0].child_by_field_name("parameters").unwrap();
    let pdecs = collect_js_param_decorators(params);
    assert_eq!(pdecs.len(), 1);
    assert_eq!(pdecs[0].utf8_text(src.as_bytes()).unwrap(), "@pdec(x)");

    let JsFnHeaderChildren { outer, inner } = collect_js_fn_header_children(methods[0]);
    assert!(
        outer
            .iter()
            .any(|(n, off)| n.kind() == "decorator" && *off == 3),
        "expected param decorator at depth offset 3 in outer: {outer:?}"
    );
    assert!(
        !inner.iter().any(|(n, _)| n.kind() == "decorator"),
        "param decorator leaked into inner: {inner:?}"
    );
}
