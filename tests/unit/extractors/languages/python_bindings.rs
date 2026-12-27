use super::*;
use crate::extractors::languages::{LanguageId, parse_source};

#[test]
fn annotation_only_assignment_does_not_bind_in_class_stmt() {
    let src = "class C:\n    foo: int\n    bar: int = 1\n";
    let tree = parse_source(LanguageId::Python, src).unwrap();
    let (mut names, mut depth_exceeded) = (HashSet::new(), false);
    let cls = tree.root_node().named_child(0).unwrap();
    let body = cls.child_by_field_name("body").unwrap();
    let mut cur = body.walk();
    for stmt in body.named_children(&mut cur) {
        collect_python_stmt_bindings(stmt, src.as_bytes(), &mut names, &mut depth_exceeded);
    }
    assert!(!depth_exceeded);
    assert!(!names.contains("foo"));
    assert!(names.contains("bar"));
}

#[test]
fn collects_pep695_type_params_and_type_alias_names() {
    let src = "def f[T, *Ts, **P](x: T): pass\ntype Alias[U] = list[U]\n";
    let tree = parse_source(LanguageId::Python, src).unwrap();
    let root = tree.root_node();
    let fn_node = root.named_child(0).unwrap();
    let alias_node = root.named_child(1).unwrap();

    let mut fn_tps = HashSet::new();
    collect_python_type_param_names(fn_node, src.as_bytes(), &mut fn_tps);
    assert!(fn_tps.contains("T"));
    assert!(fn_tps.contains("Ts"));
    assert!(fn_tps.contains("P"));

    assert_eq!(
        extract_python_type_alias_name(alias_node, src.as_bytes()).as_deref(),
        Some("Alias")
    );
    let mut alias_tps = HashSet::new();
    collect_python_type_param_names(alias_node, src.as_bytes(), &mut alias_tps);
    assert!(alias_tps.contains("U"));
}

#[test]
fn deep_python_binding_helpers_report_depth_exceeded() {
    use crate::extractors::languages::MAX_AST_DEPTH;

    let depth = MAX_AST_DEPTH + 20;
    let parens = format!("{}y{}", "(".repeat(depth), ")".repeat(depth));
    let src = format!("x = {parens}\ndel {parens}\n");
    let tree = parse_source(LanguageId::Python, &src).unwrap();
    let assign_stmt = tree.root_node().named_child(0).unwrap();
    let del_stmt = tree.root_node().named_child(1).unwrap();

    let (mut names, mut stmt_exceeded, mut del_exceeded) = (HashSet::new(), false, false);
    collect_python_stmt_bindings(assign_stmt, src.as_bytes(), &mut names, &mut stmt_exceeded);
    let _ = collect_python_delete_names(del_stmt, src.as_bytes(), &mut del_exceeded);

    assert!(stmt_exceeded);
    assert!(del_exceeded);
}
