use super::{PyClassNameAction, build_python_class_timeline};
use crate::extractors::languages::{LanguageId, parse_source};

#[test]
fn class_timeline_handles_assert_raise_for_lhs_and_dotted_import_cleanup() {
    // Arrange
    let src = concat!(
        "class C:\n",
        "    import pkg.sub\n",
        "    assert (y := 1)\n",
        "    try:\n",
        "        raise ValueError(z := 2)\n",
        "    except ValueError:\n",
        "        pass\n",
        "    for arr[x := 0] in [1]:\n",
        "        pass\n",
        "    out = y\n",
        "    del pkg\n",
        "    after = pkg.sub\n",
    );
    let tree = parse_source(LanguageId::Python, src).unwrap();
    let cls = tree.root_node().named_child(0).unwrap();
    let body = cls.child_by_field_name("body").unwrap();

    // Act
    let timeline = build_python_class_timeline(body, src.as_bytes());
    let out_pos = src.find("out =").unwrap();
    let after_pos = src.find("after =").unwrap();

    // Assert
    assert!(matches!(
        timeline.lookup("y", out_pos),
        Some(PyClassNameAction::Shadow)
    ));
    assert!(timeline.lookup("z", out_pos).is_none());
    assert!(timeline.lookup("x", out_pos).is_none());
    assert!(matches!(
        timeline.lookup("pkg.sub", out_pos),
        Some(PyClassNameAction::Import(v)) if v == "pkg.sub"
    ));
    assert!(matches!(
        timeline.lookup("pkg", after_pos),
        Some(PyClassNameAction::Del)
    ));
    assert!(matches!(
        timeline.lookup("pkg.sub", after_pos),
        Some(PyClassNameAction::Del)
    ));
}

#[test]
fn class_timeline_pre_deduplicates_wildcards_and_records_deep_expression_overflow() {
    use super::super::MAX_AST_DEPTH;

    // Arrange (#5 & #12)
    let src_wc = concat!(
        "class C:\n",
        "    from pkg_a import *\n",
        "    from pkg_b import *\n",
        "    from pkg_a import *\n",
        "    def m(self):\n",
        "        pass\n",
    );
    let tree_wc = parse_source(LanguageId::Python, src_wc).unwrap();
    let body_wc = tree_wc
        .root_node()
        .named_child(0)
        .unwrap()
        .child_by_field_name("body")
        .unwrap();
    let tl_wc = build_python_class_timeline(body_wc, src_wc.as_bytes());
    let b_pos = src_wc.find("from pkg_b").unwrap();
    let m_pos = src_wc.find("def m").unwrap();

    let depth = MAX_AST_DEPTH + 40;
    let parens = format!("{}1{}", "(".repeat(depth), ")".repeat(depth));
    let src_deep = format!("class Deep:\n    x = {parens}\n    def m(self):\n        pass\n");
    let tree_deep = parse_source(LanguageId::Python, &src_deep).unwrap();
    let body_deep = tree_deep
        .root_node()
        .named_child(0)
        .unwrap()
        .child_by_field_name("body")
        .unwrap();
    let tl_deep = build_python_class_timeline(body_deep, src_deep.as_bytes());
    let deep_m_pos = src_deep.find("def m").unwrap();

    // Act & Assert (#5): wildcards deduplicated at first occurrence byte
    let before_b: Vec<&str> = tl_wc
        .wildcards_before(b_pos)
        .iter()
        .map(|(_, w)| w.as_str())
        .collect();
    let before_m: Vec<&str> = tl_wc
        .wildcards_before(m_pos)
        .iter()
        .map(|(_, w)| w.as_str())
        .collect();
    assert_eq!(before_b, vec!["pkg_a.*"]);
    assert_eq!(before_m, vec!["pkg_a.*", "pkg_b.*"]);

    // Assert (#12): deep expression marks first_depth_exceeded_byte before subsequent methods
    assert_eq!(
        tl_deep.has_errors_before(deep_m_pos),
        (true, false),
        "expected depth_exceeded on PyClassTimeline"
    );
}

#[test]
fn extract_py_attr_path_unwraps_parenthesized_objects() {
    use super::extract_py_attr_path;

    let src = "((C)).VAL = 2\n(pkg.Sub).VAL = 3\n";
    let tree = parse_source(LanguageId::Python, src).unwrap();
    let root = tree.root_node();
    let first_lhs = root
        .named_child(0)
        .unwrap()
        .named_child(0)
        .unwrap()
        .child_by_field_name("left")
        .unwrap();
    let second_lhs = root
        .named_child(1)
        .unwrap()
        .named_child(0)
        .unwrap()
        .child_by_field_name("left")
        .unwrap();
    assert_eq!(
        extract_py_attr_path(first_lhs, src.as_bytes()),
        Some(vec!["C", "VAL"])
    );
    assert_eq!(
        extract_py_attr_path(second_lhs, src.as_bytes()),
        Some(vec!["pkg", "Sub", "VAL"])
    );
}

#[test]
fn class_timeline_preserves_global_on_del_and_tracks_nonlocal() {
    let src = concat!(
        "class C:\n",
        "    global g\n",
        "    del g\n",
        "    nonlocal n\n",
        "    n = n\n",
        "    del n\n",
        "    after = g\n",
    );
    let tree = parse_source(LanguageId::Python, src).unwrap();
    let body = tree
        .root_node()
        .named_child(0)
        .unwrap()
        .child_by_field_name("body")
        .unwrap();
    let tl = build_python_class_timeline(body, src.as_bytes());
    let after = src.find("after =").unwrap();
    assert!(matches!(
        tl.lookup("g", after),
        Some(PyClassNameAction::Global)
    ));
    assert!(matches!(
        tl.lookup("n", after),
        Some(PyClassNameAction::Nonlocal)
    ));
}

#[test]
fn class_timeline_del_clears_cond_imports_for_global_and_nonlocal() {
    // #27: `del` on `global`/`nonlocal` records a barrier clearing earlier conditional imports
    // while keeping `Global`/`Nonlocal` lookup intact.
    let src = concat!(
        "class C:\n",
        "    global g\n",
        "    nonlocal n\n",
        "    if True:\n",
        "        import mod_g as g\n",
        "        import mod_n as n\n",
        "    del g, n\n",
        "    after = (g, n)\n",
    );
    let tree = parse_source(LanguageId::Python, src).unwrap();
    let body = tree
        .root_node()
        .named_child(0)
        .unwrap()
        .child_by_field_name("body")
        .unwrap();
    let tl = build_python_class_timeline(body, src.as_bytes());
    let after = src.find("after =").unwrap();

    assert!(matches!(
        tl.lookup("g", after),
        Some(PyClassNameAction::Global)
    ));
    assert!(matches!(
        tl.lookup("n", after),
        Some(PyClassNameAction::Nonlocal)
    ));
    assert!(
        tl.cond_imports_slice("g", after).is_empty(),
        "global del failed to clear prior cond_imports"
    );
    assert!(
        tl.cond_imports_slice("n", after).is_empty(),
        "nonlocal del failed to clear prior cond_imports"
    );
}

#[test]
fn class_timeline_repeated_cond_del_over_many_dotted_imports_scales_linearly() {
    use std::fmt::Write as _;
    use std::time::Instant;

    use crate::extractors::treesitter::{ParsedSource, extract_from_tree_cached};
    use crate::models::SliceKind;

    let dotted_count = 4_000usize;
    let del_count = 10_000usize;
    let mut src = String::from("class C:\n");
    for i in 0..dotted_count {
        writeln!(src, "    import pkg.s{i}").unwrap();
    }
    src.push_str("    if cond:\n        del ");
    for i in 0..del_count {
        if i > 0 {
            src.push_str(", ");
        }
        src.push_str("pkg");
    }
    src.push_str("\n    after = pkg.s0\n");

    let tree = parse_source(LanguageId::Python, &src).unwrap();
    let body = tree
        .root_node()
        .named_child(0)
        .unwrap()
        .child_by_field_name("body")
        .unwrap();

    let start = Instant::now();
    let tl = build_python_class_timeline(body, src.as_bytes());
    let tl_elapsed = start.elapsed();

    let after = src.find("after =").unwrap();
    assert!(matches!(
        tl.lookup("pkg.s0", after),
        Some(PyClassNameAction::Del)
    ));
    assert_eq!(tl.cond_imports_slice("pkg.s0", after).len(), 1);
    assert_eq!(tl.cond_imports_slice("pkg.s0", after)[0].1, "pkg.s0");
    assert_eq!(tl.cond_imports_slice("pkg.s3999", after).len(), 1);

    let parsed = ParsedSource::new(LanguageId::Python, src, tree);
    let extract_start = Instant::now();
    let after_deps = extract_from_tree_cached(&parsed, Some("C.after"), SliceKind::Deps, "C.after")
        .unwrap()
        .canonical;
    let cls_deps = extract_from_tree_cached(&parsed, Some("C"), SliceKind::Deps, "C")
        .unwrap()
        .canonical;
    let extract_elapsed = extract_start.elapsed();

    assert_eq!(after_deps, "import:pkg\nimport:pkg.s0");
    assert!(cls_deps.contains("import:pkg.s0"), "{cls_deps}");
    assert!(cls_deps.contains("import:pkg.s3999"), "{cls_deps}");
    assert!(
        tl_elapsed.as_secs_f64() < 1.0 && extract_elapsed.as_secs_f64() < 2.0,
        "K={dotted_count} D={del_count} repeated cond del took too long: tl={tl_elapsed:?}, extract={extract_elapsed:?}"
    );
}

#[test]
fn class_timeline_cond_del_reimport_cond_del_and_uncond_clear_dotted_semantics() {
    use crate::extractors::treesitter::{ParsedSource, extract_from_tree_cached};
    use crate::models::SliceKind;

    let deps_of = |src: &str, sel: &str| {
        let tree = parse_source(LanguageId::Python, src).unwrap();
        let parsed = ParsedSource::new(LanguageId::Python, src.to_owned(), tree);
        extract_from_tree_cached(&parsed, Some(sel), SliceKind::Deps, sel)
            .unwrap()
            .canonical
    };

    let src = concat!(
        "import other as pkg\n",
        "class CRedemote:\n",
        "    import pkg.s0\n",
        "    if cond1:\n",
        "        del pkg\n",
        "    import pkg.s0\n",
        "    if cond2:\n",
        "        del pkg\n",
        "    y = pkg.s0.run()\n",
        "class CUncondClearAfterCondDel:\n",
        "    import pkg.s0\n",
        "    if cond1:\n",
        "        del pkg\n",
        "    del pkg\n",
        "    y = pkg.s0.run()\n",
        "class CUncondClearAfterCondImport:\n",
        "    if cond1:\n",
        "        import pkg.s0\n",
        "    if cond2:\n",
        "        del pkg\n",
        "    del pkg\n",
        "    y = pkg.s0.run()\n",
    );

    // Re-importing `pkg.s0` unconditionally after a conditional `del pkg` must allow a second
    // conditional `del pkg` to demote `pkg.s0` again while also falling through to outer `other`.
    for sel in ["CRedemote.y", "CRedemote"] {
        let d = deps_of(src, sel);
        for expected in [
            "import:pkg.s0",
            "call:pkg.s0.run",
            "import:other",
            "call:other.s0.run",
        ] {
            assert!(d.contains(expected), "{sel} missing {expected}: {d}");
        }
    }

    // An unconditional `del pkg` after conditional `del pkg` or conditional `import pkg.s0`
    // must still clear the demoted/conditional dotted entry so `pkg.s0` does not leak.
    for sel in [
        "CUncondClearAfterCondDel.y",
        "CUncondClearAfterCondImport.y",
    ] {
        assert_eq!(
            deps_of(src, sel),
            "call:other.s0.run\nimport:other",
            "{sel} leaked cleared dotted import"
        );
    }
}
