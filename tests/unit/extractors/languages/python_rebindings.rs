use super::super::{LanguageId, build_cached_symbol_index, parse_source};

#[test]
fn test_python_rebindings_class_pep3110_and_pep526_attr_annotation() {
    let src = concat!(
        "class A:\n",
        "    X = 1\n",
        "class C:\n",
        "    try:\n",
        "        pass\n",
        "    except ValueError as A:\n",
        "        pass\n",
        "    A.X = 2\n",
        "class D:\n",
        "    Y = 1\n",
        "D.Y: int\n",
    );
    let tree = parse_source(LanguageId::Python, src).unwrap();
    let idx = build_cached_symbol_index(LanguageId::Python, tree.root_node(), src.as_bytes());
    assert!(idx.get("A.X").unwrap().len() > 1);
    assert_eq!(idx.get("D.Y").unwrap().len(), 1);
}

#[test]
fn test_python_rebindings_parenthesized_attr_and_comment_in_as_pattern() {
    let cases = [
        "class C:\n    VAL = 1\n(C).VAL = 2\n",
        "class C:\n    VAL = 1\ndel (C).VAL\n",
        "class C:\n    VAL = 1\n(C).VAL += 1\n",
        "class C:\n    VAL = 1\n((C)).VAL = 2\n",
    ];
    for src in cases {
        let tree = parse_source(LanguageId::Python, src).unwrap();
        let idx = build_cached_symbol_index(LanguageId::Python, tree.root_node(), src.as_bytes());
        assert!(
            idx.get("C.VAL").unwrap().len() > 1,
            "missing parenthesized attr rebinding for:\n{src}"
        );
    }

    let match_src = concat!(
        "Y = 1\n",
        "match 0:\n",
        "    case (\n",
        "        0\n",
        "        # comment\n",
        "        as Y\n",
        "    ):\n",
        "        pass\n",
    );
    let tree = parse_source(LanguageId::Python, match_src).unwrap();
    let idx = build_cached_symbol_index(LanguageId::Python, tree.root_node(), match_src.as_bytes());
    assert!(
        idx.get("Y").unwrap().len() > 1,
        "missing match/case as_pattern capture with comment"
    );
}

#[test]
fn test_python_rebindings_deep_subscript_as_pattern_enforces_depth_without_stack_overflow() {
    // Shallow `a[0 as TARGET] = 1` still records the rebinding.
    let shallow = "TARGET = 1\na[0 as TARGET] = 1\n";
    let shallow_tree = parse_source(LanguageId::Python, shallow).unwrap();
    let shallow_idx = build_cached_symbol_index(
        LanguageId::Python,
        shallow_tree.root_node(),
        shallow.as_bytes(),
    );
    assert!(
        shallow_idx.get("TARGET").unwrap().len() > 1,
        "shallow subscript as_pattern rebinding must still be indexed"
    );

    // #1: depth=5000 must enforce MAX_AST_DEPTH (never reach deeply buried TARGET),
    // and depth=7000 must complete cleanly without Rust stack overflow (SIGABRT).
    for depth in [5_000usize, 7_000usize] {
        let mut src = String::from("TARGET = 1\n");
        for _ in 0..depth {
            src.push_str("a[0 as ");
        }
        src.push_str("TARGET");
        for _ in 0..depth {
            src.push(']');
        }
        src.push_str(" = 1\n");
        let tree = parse_source(LanguageId::Python, &src).unwrap();
        let idx = build_cached_symbol_index(LanguageId::Python, tree.root_node(), src.as_bytes());
        assert_eq!(
            idx.get("TARGET").unwrap().len(),
            1,
            "depth={depth} subscript/as_pattern chain bypassed MAX_AST_DEPTH"
        );
    }

    // Attribute fallback path `(0 as ...).x = 1` also enforces shared depth without recursion.
    let depth = 5_000usize;
    let mut attr_src = String::from("TARGET = 1\n");
    for _ in 0..depth {
        attr_src.push_str("(0 as ");
    }
    attr_src.push_str("TARGET");
    for _ in 0..depth {
        attr_src.push_str(").x");
    }
    attr_src.push_str(" = 1\n");
    let attr_tree = parse_source(LanguageId::Python, &attr_src).unwrap();
    let attr_idx = build_cached_symbol_index(
        LanguageId::Python,
        attr_tree.root_node(),
        attr_src.as_bytes(),
    );
    assert_eq!(
        attr_idx.get("TARGET").unwrap().len(),
        1,
        "deep attribute/as_pattern chain bypassed MAX_AST_DEPTH"
    );
}

#[test]
fn test_python_rebindings_conditional_del_and_except_preserve_local_bound() {
    // #18: conditional `del x` and `except ... as x` exit must not clear pre-existing local_bound
    // entries in a class body, so subsequent `x.attr = 2` still records a rebinding on `C.x.attr`.
    let cond_del_src = concat!(
        "class C:\n",
        "    class x:\n",
        "        attr = 1\n",
        "    if True:\n",
        "        del x\n",
        "    x.attr = 2\n",
    );
    let except_src = concat!(
        "class C:\n",
        "    class x:\n",
        "        attr = 1\n",
        "    try:\n",
        "        pass\n",
        "    except ValueError as x:\n",
        "        pass\n",
        "    x.attr = 2\n",
    );
    let except_star_src = concat!(
        "class C:\n",
        "    class x:\n",
        "        attr = 1\n",
        "    try:\n",
        "        pass\n",
        "    except* ValueError as x:\n",
        "        pass\n",
        "    x.attr = 2\n",
    );
    for (label, src) in [
        ("cond_del", cond_del_src),
        ("except", except_src),
        ("except_star", except_star_src),
    ] {
        let tree = parse_source(LanguageId::Python, src).unwrap();
        let idx = build_cached_symbol_index(LanguageId::Python, tree.root_node(), src.as_bytes());
        assert_eq!(
            idx.get("C.x.attr").unwrap().len(),
            2,
            "{label}: expected 2 defs (AMBIGUOUS_TARGET) for C.x.attr"
        );
    }

    // Unconditional `del x` still unbinds local `x` so `x.attr = 2` targets module `x.attr`.
    let uncond_del_src = concat!(
        "class x:\n",
        "    attr = 1\n",
        "class C:\n",
        "    class x:\n",
        "        attr = 1\n",
        "    del x\n",
        "    x.attr = 2\n",
    );
    let tree = parse_source(LanguageId::Python, uncond_del_src).unwrap();
    let idx = build_cached_symbol_index(
        LanguageId::Python,
        tree.root_node(),
        uncond_del_src.as_bytes(),
    );
    assert_eq!(idx.get("C.x.attr").unwrap().len(), 1);
    assert_eq!(idx.get("x.attr").unwrap().len(), 2);
}

#[test]
fn test_python_rebindings_conditional_del_and_except_dual_scope_soundness() {
    // Dual soundness: when both module `x` and local `C.x` exist, conditional `del x` or
    // `except ... as x` exit may leave `x` bound locally OR unbound (falling through to module `x`).
    for dual_src in [
        concat!(
            "class x:\n    attr = 1\n",
            "class C:\n    class x:\n        attr = 1\n",
            "    if cond:\n        del x\n",
            "    x.attr = 2\n",
        ),
        concat!(
            "class x:\n    attr = 1\n",
            "class C:\n    class x:\n        attr = 1\n",
            "    try:\n        pass\n",
            "    except ValueError as x:\n        pass\n",
            "    x.attr = 2\n",
        ),
    ] {
        let tree = parse_source(LanguageId::Python, dual_src).unwrap();
        let idx =
            build_cached_symbol_index(LanguageId::Python, tree.root_node(), dual_src.as_bytes());
        assert_eq!(idx.get("C.x.attr").unwrap().len(), 2);
        assert_eq!(idx.get("x.attr").unwrap().len(), 2);
    }

    // Unconditional rebind after conditional `del` clears maybe-unbound state.
    let rebind_src = concat!(
        "class x:\n    attr = 1\n",
        "class C:\n    class x:\n        attr = 1\n",
        "    if cond:\n        del x\n",
        "    x = object()\n",
        "    x.attr = 2\n",
    );
    let tree = parse_source(LanguageId::Python, rebind_src).unwrap();
    let idx =
        build_cached_symbol_index(LanguageId::Python, tree.root_node(), rebind_src.as_bytes());
    assert_eq!(idx.get("x.attr").unwrap().len(), 1);
    assert_eq!(idx.get("C.x.attr").unwrap().len(), 2);
}

#[test]
fn test_python_rebindings_pass48_38_short_circuit_walrus_keeps_root_ambiguous() {
    use crate::errors::ClaimLockError;
    use crate::extractors::treesitter::{ParsedSource, extract_from_tree_cached};
    use crate::models::{IssueKind, SliceKind};

    let cases = [
        (
            "and_rhs",
            "class Target:\n    attr = 1\nclass C:\n    _ = False and (Target := object())\n    Target.attr = 2\n",
        ),
        (
            "or_rhs",
            "class Target:\n    attr = 1\nclass C:\n    _ = True or (Target := object())\n    Target.attr = 2\n",
        ),
        (
            "ternary_branch",
            "class Target:\n    attr = 1\nclass C:\n    _ = (Target := object()) if cond else 0\n    Target.attr = 2\n",
        ),
        (
            "chained_cmp",
            "class Target:\n    attr = 1\nclass C:\n    _ = 1 < 0 < (Target := object())\n    Target.attr = 2\n",
        ),
        (
            "assert_msg",
            "class Target:\n    attr = 1\nclass C:\n    assert True, (Target := object())\n    Target.attr = 2\n",
        ),
        (
            "comp_body",
            "class Target:\n    attr = 1\nclass C:\n    _ = [(Target := object()) for _ in []]\n    Target.attr = 2\n",
        ),
    ];
    for (label, src) in cases {
        let tree = parse_source(LanguageId::Python, src).unwrap();
        let parsed = ParsedSource::new(LanguageId::Python, src.to_owned(), tree);
        let err = extract_from_tree_cached(
            &parsed,
            Some("Target.attr"),
            SliceKind::Value,
            "Target.attr",
        )
        .unwrap_err();
        assert!(
            matches!(
                err,
                ClaimLockError::TargetResolution {
                    kind: IssueKind::AmbiguousTarget,
                    ..
                }
            ),
            "{label}: expected AmbiguousTarget for Target.attr, got {err:?}"
        );
    }

    // Positive control: unconditional `left` of `and` binds local `Target` before `Target.attr = 2`.
    let uncond = "class Target:\n    attr = 1\nclass C:\n    _ = (Target := object()) and True\n    Target.attr = 2\n";
    let tree = parse_source(LanguageId::Python, uncond).unwrap();
    let idx = build_cached_symbol_index(LanguageId::Python, tree.root_node(), uncond.as_bytes());
    assert_eq!(idx.get("Target.attr").unwrap().len(), 1);
}
