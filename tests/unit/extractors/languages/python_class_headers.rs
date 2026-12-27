use super::super::python_class_scope::{PyClassNameAction, build_python_class_timeline};
use crate::extractors::languages::{LanguageId, parse_source};

#[test]
fn class_headers_skip_conditional_for_left_and_keep_unconditional_rhs_walrus() {
    let src = concat!(
        "class C:\n",
        "    for arr[x := 0] in (r := [1]):\n",
        "        pass\n",
        "    if (c := cond()):\n",
        "        pass\n",
        "    after = c\n",
    );
    let tree = parse_source(LanguageId::Python, src).unwrap();
    let body = tree
        .root_node()
        .named_child(0)
        .unwrap()
        .child_by_field_name("body")
        .unwrap();
    let tl = build_python_class_timeline(body, src.as_bytes());
    let after_pos = src.find("after =").unwrap();

    assert!(tl.lookup("x", after_pos).is_none());
    assert!(matches!(
        tl.lookup("r", after_pos),
        Some(PyClassNameAction::Shadow)
    ));
    assert!(matches!(
        tl.lookup("c", after_pos),
        Some(PyClassNameAction::Shadow)
    ));
}

#[test]
fn class_headers_handle_parenthesized_with_as_forms_and_delete_walrus_order() {
    let with_cases = [
        (
            "single",
            "class C:\n    with (ctx() as x):\n        inside = x()\n    after = x()\n",
            vec!["x"],
            vec![],
        ),
        (
            "trailing_comma",
            "class C:\n    with (ctx() as x,):\n        inside = x()\n    after = x()\n",
            vec!["x"],
            vec![],
        ),
        (
            // #39: 2nd+ `with` items are conditional because the 1st CM's `__exit__` can suppress
            // exceptions raised while entering later items.
            "multi_item",
            "class C:\n    with (a() as x, b() as y):\n        inside = (x(), y())\n    after = (x(), y())\n",
            vec!["x"],
            vec!["y"],
        ),
        (
            "tuple_target",
            "class C:\n    with (ctx() as (x, y)):\n        inside = (x(), y())\n    after = (x(), y())\n",
            vec!["x", "y"],
            vec![],
        ),
    ];
    for (label, src, expected_shadowed, expected_conditional) in with_cases {
        let tree = parse_source(LanguageId::Python, src).unwrap();
        let body = tree
            .root_node()
            .named_child(0)
            .unwrap()
            .child_by_field_name("body")
            .unwrap();
        let tl = build_python_class_timeline(body, src.as_bytes());
        let inside_pos = src.find("inside =").unwrap();
        let after_pos = src.find("after =").unwrap();
        for name in expected_shadowed {
            assert!(
                matches!(tl.lookup(name, inside_pos), Some(PyClassNameAction::Shadow)),
                "{label}: expected {name} shadowed at inside"
            );
            assert!(
                matches!(tl.lookup(name, after_pos), Some(PyClassNameAction::Shadow)),
                "{label}: expected {name} shadowed at after"
            );
        }
        for name in expected_conditional {
            assert!(
                tl.lookup(name, after_pos).is_none(),
                "{label}: expected {name} conditional (not unconditionally shadowed) at after"
            );
        }
    }

    let del_src = concat!(
        "class C:\n",
        "    X = 0\n",
        "    del X, a[X := 1]\n",
        "    mid = X\n",
        "    del a[X := 2], X\n",
        "    after = X\n",
    );
    let tree = parse_source(LanguageId::Python, del_src).unwrap();
    let body = tree
        .root_node()
        .named_child(0)
        .unwrap()
        .child_by_field_name("body")
        .unwrap();
    let tl = build_python_class_timeline(body, del_src.as_bytes());
    let mid_pos = del_src.find("mid =").unwrap();
    let after_pos = del_src.find("after =").unwrap();
    assert!(matches!(
        tl.lookup("X", mid_pos),
        Some(PyClassNameAction::Shadow)
    ));
    assert!(matches!(
        tl.lookup("X", after_pos),
        Some(PyClassNameAction::Del)
    ));
}
