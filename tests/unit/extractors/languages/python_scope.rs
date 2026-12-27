use super::*;
use crate::extractors::languages::{LanguageId, parse_source};

#[test]
fn test_python_scope_bindings_handles_globals_nonlocals_params_and_local_shadows() {
    // Arrange
    let src = concat!(
        "def f(param_req):\n",
        "    global g_db\n",
        "    nonlocal nl_db\n",
        "    g_db = 1\n",
        "    nl_db = 2\n",
        "    local_x = 3\n",
        "    with ctx() as w_var:\n",
        "        pass\n",
        "    for f_var in items:\n",
        "        pass\n",
        "    if (walrus := 4):\n",
        "        pass\n",
    );
    let tree = parse_source(LanguageId::Python, src).unwrap();
    let fn_node = tree.root_node().named_child(0).unwrap();
    let body = fn_node.child_by_field_name("body").unwrap();
    let params = fn_node.child_by_field_name("parameters");

    // Act
    let bindings = extract_python_scope_bindings(body, params, src.as_bytes());

    // Assert
    assert!(!bindings.exhausted);
    assert!(bindings.globals.contains("g_db"));
    assert!(!bindings.shadowed.contains("g_db"));
    assert!(!bindings.shadowed.contains("nl_db"));
    for name in ["param_req", "local_x", "w_var", "f_var", "walrus"] {
        assert!(bindings.shadowed.contains(name), "missing shadow: {name}");
    }
}

#[test]
fn test_python_class_bindings_before_honors_statement_order_and_del() {
    // Arrange
    let src = concat!(
        "class C:\n",
        "    X = json.dumps(1)\n",
        "    import simplejson as json\n",
        "    Y = json.dumps(2)\n",
        "    del json\n",
        "    W = json.dumps(3)\n",
    );
    let tree = parse_source(LanguageId::Python, src).unwrap();
    let cls = tree.root_node().named_child(0).unwrap();
    let body = cls.child_by_field_name("body").unwrap();
    let x_pos = src.find("X =").unwrap();
    let y_pos = src.find("Y =").unwrap();
    let w_pos = src.find("W =").unwrap();

    // Act
    let before_x = extract_python_class_bindings_before(body, src.as_bytes(), x_pos);
    let before_y = extract_python_class_bindings_before(body, src.as_bytes(), y_pos);
    let before_w = extract_python_class_bindings_before(body, src.as_bytes(), w_pos);

    // Assert
    assert_eq!(before_x.map.get("json"), None);
    assert_eq!(
        before_y.map.get("json").map(String::as_str),
        Some("simplejson")
    );
    assert_eq!(before_w.map.get("json"), None);
    assert!(!before_w.shadowed.contains("json"));
}

#[test]
fn test_python_scope_preserves_local_import_for_global_declared_name() {
    let src = concat!(
        "def f():\n",
        "    global secret\n",
        "    import other_pkg as secret\n",
        "    return secret.run()\n",
    );
    let tree = parse_source(LanguageId::Python, src).unwrap();
    let fn_node = tree.root_node().named_child(0).unwrap();
    let body = fn_node.child_by_field_name("body").unwrap();
    let params = fn_node.child_by_field_name("parameters");

    let bindings = extract_python_scope_bindings(body, params, src.as_bytes());
    assert!(bindings.globals.contains("secret"));
    assert_eq!(bindings.map.get("secret"), None);
    assert!(
        bindings
            .cond_imports
            .get("secret")
            .is_some_and(|targets| targets.contains("other_pkg"))
    );
}
