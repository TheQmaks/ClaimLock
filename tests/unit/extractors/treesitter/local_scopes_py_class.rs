use std::fmt::Write as _;
use std::time::Instant;

use crate::extractors::languages::{LanguageId, parse_source};
use crate::extractors::treesitter::{ParsedSource, extract_from_tree_cached};
use crate::models::SliceKind;

fn deps_of(src: &str, selector: &str) -> String {
    let tree = parse_source(LanguageId::Python, src).unwrap();
    let parsed = ParsedSource::new(LanguageId::Python, src.to_owned(), tree);
    extract_from_tree_cached(&parsed, Some(selector), SliceKind::Deps, selector)
        .unwrap()
        .canonical
}

#[test]
fn nested_case_pattern_in_class_body_scales_linearly() {
    let depth = 120usize;
    let count = 2_000usize;
    let mut src = String::from("class C:\n    match 0:\n        case ");
    for _ in 0..depth {
        src.push('[');
    }
    for i in 0..count {
        if i > 0 {
            src.push_str(", ");
        }
        write!(src, "v{i}").unwrap();
    }
    for _ in 0..depth {
        src.push(']');
    }
    src.push_str(":\n            pass\n");

    let tree = parse_source(LanguageId::Python, &src).unwrap();
    let parsed = ParsedSource::new(LanguageId::Python, src, tree);
    let start = Instant::now();
    let deps = extract_from_tree_cached(&parsed, Some("C"), SliceKind::Deps, "C")
        .unwrap()
        .canonical;
    let elapsed = start.elapsed();

    assert_eq!(deps, "");
    assert!(
        elapsed.as_secs_f64() < 2.0,
        "D={depth} N={count} nested case_pattern took too long: {elapsed:?}"
    );
}

#[test]
fn inline_class_wildcards_do_not_reemit_quadratically() {
    let count = 2_000usize;
    let mut src = String::from("class C:\n");
    for i in 0..count {
        writeln!(src, "    from m{i} import *\n    x{i} = u{i}").unwrap();
    }

    let tree = parse_source(LanguageId::Python, &src).unwrap();
    let parsed = ParsedSource::new(LanguageId::Python, src, tree);
    let start = Instant::now();
    let deps = extract_from_tree_cached(&parsed, Some("C"), SliceKind::Deps, "C")
        .unwrap()
        .canonical;
    let elapsed = start.elapsed();

    assert!(deps.contains("import:m0.*"), "{deps}");
    assert!(deps.contains(&format!("import:m{}.*", count - 1)), "{deps}");
    assert!(
        elapsed.as_secs_f64() < 2.0,
        "{count} inline class wildcards took too long: {elapsed:?}"
    );
}

#[test]
fn conditional_class_bindings_preserve_live_imports() {
    let src = concat!(
        "import secret\n",
        "class C1:\n",
        "    if False: secret = None\n",
        "    y = secret.run()\n",
        "class C2:\n",
        "    if False: import other_pkg as secret\n",
        "    y = secret.run()\n",
        "class C3:\n",
        "    import other_pkg as local_s\n",
        "    if False: del local_s\n",
        "    y = local_s.run()\n",
    );

    let c1_y = deps_of(src, "C1.y");
    let c1 = deps_of(src, "C1");
    for d in [&c1_y, &c1] {
        assert!(d.contains("import:secret"), "C1 missing import:secret: {d}");
        assert!(
            d.contains("call:secret.run"),
            "C1 missing call:secret.run: {d}"
        );
    }

    let c2_y = deps_of(src, "C2.y");
    let c2 = deps_of(src, "C2");
    for d in [&c2_y, &c2] {
        assert!(d.contains("import:secret"), "C2 missing import:secret: {d}");
        assert!(
            d.contains("call:secret.run"),
            "C2 missing call:secret.run: {d}"
        );
        assert!(
            d.contains("import:other_pkg"),
            "C2 missing import:other_pkg: {d}"
        );
        assert!(
            d.contains("call:other_pkg.run"),
            "C2 missing call:other_pkg.run: {d}"
        );
    }

    let c3_y = deps_of(src, "C3.y");
    let c3 = deps_of(src, "C3");
    for d in [&c3_y, &c3] {
        assert!(
            d.contains("import:other_pkg"),
            "C3 missing import:other_pkg: {d}"
        );
        assert!(
            d.contains("call:other_pkg.run"),
            "C3 missing call:other_pkg.run: {d}"
        );
    }
}

#[test]
fn conditional_class_import_overrides_and_shadow_ordering() {
    let src = concat!(
        "import secret\n",
        "class UncondAfterCond:\n",
        "    if cond:\n",
        "        import pkg_a as secret\n",
        "    secret = 1\n",
        "    y = secret.run()\n",
        "class CondAfterShadow:\n",
        "    secret = 1\n",
        "    if cond:\n",
        "        import pkg_a as secret\n",
        "    y = secret.run()\n",
        "class UncondImportAfterCond:\n",
        "    if cond:\n",
        "        import pkg_a as secret\n",
        "    import pkg_b as secret\n",
        "    y = secret.run()\n",
        "class CondDottedCleared:\n",
        "    if cond:\n",
        "        import pkg.sub\n",
        "    import other as pkg\n",
        "    y = pkg.sub.run()\n",
    );

    assert_eq!(deps_of(src, "UncondAfterCond.y"), "call:*.run");
    assert_eq!(
        deps_of(src, "CondAfterShadow.y"),
        "call:pkg_a.run\nimport:pkg_a"
    );
    assert_eq!(
        deps_of(src, "UncondImportAfterCond.y"),
        "call:pkg_b.run\nimport:pkg_b"
    );
    assert_eq!(
        deps_of(src, "CondDottedCleared.y"),
        "call:other.sub.run\nimport:other"
    );
}

#[test]
fn conditional_for_while_try_match_preserve_prior_class_imports() {
    let src = concat!(
        "class C:\n",
        "    import other_pkg as s\n",
        "    for s in items:\n",
        "        pass\n",
        "    while cond:\n",
        "        s = None\n",
        "    try:\n",
        "        maybe_fail()\n",
        "        del s\n",
        "    except Exception:\n",
        "        pass\n",
        "    match val:\n",
        "        case s:\n",
        "            pass\n",
        "    y = s.run()\n",
    );
    for sel in ["C.y", "C"] {
        let d = deps_of(src, sel);
        assert!(d.contains("import:other_pkg"), "{sel}: {d}");
        assert!(d.contains("call:other_pkg.run"), "{sel}: {d}");
    }
}

#[test]
fn pep3110_class_except_preserves_prior_class_import_and_shadows_inside_handler() {
    let src = concat!(
        "class C:\n",
        "    import other_pkg as foo\n",
        "    try:\n",
        "        do_work()\n",
        "    except ValueError as foo:\n",
        "        inside = foo.msg()\n",
        "    y = foo.run()\n",
        "class CGroup:\n",
        "    import other_pkg as foo\n",
        "    try:\n",
        "        do_work()\n",
        "    except* ValueError as foo:\n",
        "        inside = foo.msg()\n",
        "    y = foo.run()\n",
    );
    for sel in ["C.y", "C", "CGroup.y", "CGroup"] {
        let d = deps_of(src, sel);
        assert!(d.contains("import:other_pkg"), "{sel}: {d}");
        assert!(d.contains("call:other_pkg.run"), "{sel}: {d}");
    }
    let c = deps_of(src, "C");
    assert!(
        !c.contains("call:other_pkg.msg"),
        "C leaked handler alias: {c}"
    );
    let cg = deps_of(src, "CGroup");
    assert!(
        !cg.contains("call:other_pkg.msg"),
        "CGroup leaked handler alias: {cg}"
    );
}

#[test]
fn class_global_del_and_nonlocal_preserve_target_scopes() {
    let src = concat!(
        "import secret\n",
        "import math\n",
        "class Box[secret]:\n",
        "    global secret\n",
        "    if False: del secret\n",
        "    y = secret.run()\n",
        "class BoxUncondDel[secret]:\n",
        "    global secret\n",
        "    del secret\n",
        "    y = secret.run()\n",
        "def outer(math):\n",
        "    class Inner:\n",
        "        global math\n",
        "        if False: del math\n",
        "        type Alias = math.sqrt(81)\n",
        "    return Inner\n",
        "def outer_nonlocal():\n",
        "    import math as s\n",
        "    class Inner:\n",
        "        nonlocal s\n",
        "        s = s\n",
        "        y = s.sqrt(36)\n",
        "    return Inner\n",
    );

    assert_eq!(deps_of(src, "Box.y"), "call:secret.run\nimport:secret");
    assert_eq!(
        deps_of(src, "BoxUncondDel.y"),
        "call:secret.run\nimport:secret"
    );
    let outer = deps_of(src, "outer");
    assert!(outer.contains("call:math.sqrt"), "{outer}");
    assert!(outer.contains("import:math"), "{outer}");
    let outer_nl = deps_of(src, "outer_nonlocal");
    assert!(outer_nl.contains("call:math.sqrt"), "{outer_nl}");
    assert!(outer_nl.contains("import:math"), "{outer_nl}");
}

#[test]
fn pep695_lazy_type_param_bounds_in_methods_and_nested_classes() {
    let src = concat!(
        "class C1:\n",
        "    def m[T: LateImp](self, d=EarlyOnly):\n",
        "        pass\n",
        "    class Inner[T: LateImp]:\n",
        "        pass\n",
        "    from other_pkg import LateImp, EarlyOnly\n",
        "import X_mod\n",
        "class C2:\n",
        "    X_mod = int\n",
        "    def m[T: X_mod](self):\n",
        "        pass\n",
        "    del X_mod\n",
    );

    let c1_m = deps_of(src, "C1.m");
    assert!(c1_m.contains("import:other_pkg.LateImp"), "C1.m: {c1_m}");
    assert!(
        !c1_m.contains("import:other_pkg.EarlyOnly"),
        "C1.m default leaked lazy import: {c1_m}"
    );
    let c1_inner = deps_of(src, "C1.Inner");
    assert!(
        c1_inner.contains("import:other_pkg.LateImp"),
        "C1.Inner: {c1_inner}"
    );
    for sel in ["C2.m", "C2"] {
        let d = deps_of(src, sel);
        assert!(d.contains("import:X_mod"), "{sel}: {d}");
    }
}

#[test]
fn pep3110_class_except_does_not_leak_into_nested_def_class_or_type_alias() {
    // #8: class-body `except` aliases shadow direct statements and default params, while nested
    // `def`, `class`, `lambda`, and lazy PEP 695 `type` aliases resolve outer `from mod import foo`.
    let src = concat!(
        "from mod import foo\n",
        "class CDirect:\n",
        "    import other_pkg as bar\n",
        "    try:\n",
        "        pass\n",
        "    except ValueError as foo:\n",
        "        y = foo()\n",
        "        z = bar.run()\n",
        "        def m_def(self, d=foo):\n",
        "            return d\n",
        "class CMethod:\n",
        "    try:\n",
        "        pass\n",
        "    except ValueError as foo:\n",
        "        def m(self):\n",
        "            return foo()\n",
        "class CInner:\n",
        "    try:\n",
        "        pass\n",
        "    except ValueError as foo:\n",
        "        class Inner:\n",
        "            val = foo()\n",
        "class CAlias:\n",
        "    try:\n",
        "        pass\n",
        "    except ValueError as foo:\n",
        "        type Alias = foo\n",
        "class CLambdaComp:\n",
        "    try:\n",
        "        pass\n",
        "    except ValueError as foo:\n",
        "        lam = lambda: foo()\n",
    );

    let c_direct = deps_of(src, "CDirect");
    assert!(
        !c_direct.contains("mod.foo"),
        "CDirect direct/default foo must stay shadowed: {c_direct}"
    );
    assert!(
        c_direct.contains("import:other_pkg") && c_direct.contains("call:other_pkg.run"),
        "CDirect lost class import bar inside except: {c_direct}"
    );
    for sel in ["CMethod", "CInner", "CLambdaComp"] {
        let d = deps_of(src, sel);
        assert!(d.contains("import:mod.foo"), "{sel}: {d}");
        assert!(d.contains("call:mod.foo"), "{sel}: {d}");
    }
    let c_alias = deps_of(src, "CAlias");
    assert!(c_alias.contains("import:mod.foo"), "CAlias: {c_alias}");
}

#[test]
fn pep3110_class_except_star_does_not_leak_into_nested_def_class_or_type_alias() {
    let src = concat!(
        "from mod import foo\n",
        "class CStarDirect:\n",
        "    try:\n",
        "        pass\n",
        "    except* ValueError as foo:\n",
        "        y = foo()\n",
        "class CStarMethod:\n",
        "    try:\n",
        "        pass\n",
        "    except* ValueError as foo:\n",
        "        def m(self):\n",
        "            return foo()\n",
        "class CStarInner:\n",
        "    try:\n",
        "        pass\n",
        "    except* ValueError as foo:\n",
        "        class Inner:\n",
        "            val = foo()\n",
        "class CStarAlias:\n",
        "    try:\n",
        "        pass\n",
        "    except* ValueError as foo:\n",
        "        type Alias = foo\n",
    );

    let direct = deps_of(src, "CStarDirect");
    assert!(!direct.contains("mod.foo"), "CStarDirect: {direct}");
    for sel in ["CStarMethod", "CStarInner"] {
        let d = deps_of(src, sel);
        assert!(d.contains("import:mod.foo"), "{sel}: {d}");
        assert!(d.contains("call:mod.foo"), "{sel}: {d}");
    }
    let alias = deps_of(src, "CStarAlias");
    assert!(alias.contains("import:mod.foo"), "CStarAlias: {alias}");
}

#[test]
fn class_match_case_shadows_captures_in_guard_and_body_without_leaking() {
    // #9: class-body `case_clause` shadows captures inside guard & body, does NOT leak to
    // subsequent sibling `case` clauses, post-`match` statements, nested `def`/`class`, or
    // `match` subject / `global` declarations.
    let src = concat!(
        "from mod import A\n",
        "class ClsCase:\n",
        "    match 1:\n",
        "        case A if A.check():\n",
        "            y = A.run()\n",
        "class ClsCaseAfter:\n",
        "    match 1:\n",
        "        case A if A.check():\n",
        "            y = A.run()\n",
        "        case _:\n",
        "            s = A.sib()\n",
        "    z = A.after()\n",
        "class ClsCaseNested:\n",
        "    match 1:\n",
        "        case A:\n",
        "            def m(self):\n",
        "                return A.run()\n",
        "            class Inner:\n",
        "                val = A.inner()\n",
        "class ClsCaseSubject:\n",
        "    match A:\n",
        "        case A:\n",
        "            y = A.run()\n",
        "class ClsCaseGlobal:\n",
        "    global A\n",
        "    match 1:\n",
        "        case A if A.check():\n",
        "            y = A.run()\n",
        "class ClsCaseClassPat:\n",
        "    match 1:\n",
        "        case A(A) if A.check():\n",
        "            y = A.run()\n",
    );

    let cls = deps_of(src, "ClsCase");
    assert!(cls.contains("call:*.check"), "ClsCase: {cls}");
    assert!(cls.contains("call:*.run"), "ClsCase: {cls}");
    assert!(!cls.contains("mod.A"), "ClsCase leaked mod.A: {cls}");

    let after = deps_of(src, "ClsCaseAfter");
    assert!(after.contains("call:*.check"), "ClsCaseAfter: {after}");
    assert!(after.contains("call:*.run"), "ClsCaseAfter: {after}");
    assert!(after.contains("call:mod.A.sib"), "ClsCaseAfter: {after}");
    assert!(after.contains("call:mod.A.after"), "ClsCaseAfter: {after}");
    assert!(after.contains("import:mod.A"), "ClsCaseAfter: {after}");
    assert_eq!(
        deps_of(src, "ClsCaseAfter.z"),
        "call:mod.A.after\nimport:mod.A"
    );

    let nested = deps_of(src, "ClsCaseNested");
    assert!(nested.contains("import:mod.A"), "ClsCaseNested: {nested}");
    assert!(nested.contains("call:mod.A.run"), "ClsCaseNested: {nested}");
    assert!(
        nested.contains("call:mod.A.inner"),
        "ClsCaseNested: {nested}"
    );

    let subj = deps_of(src, "ClsCaseSubject");
    assert!(subj.contains("import:mod.A"), "ClsCaseSubject: {subj}");
    assert!(subj.contains("call:*.run"), "ClsCaseSubject: {subj}");
    assert!(
        !subj.contains("call:mod.A.run"),
        "ClsCaseSubject leaked into case body: {subj}"
    );

    let glb = deps_of(src, "ClsCaseGlobal");
    assert!(glb.contains("import:mod.A"), "ClsCaseGlobal: {glb}");
    assert!(glb.contains("call:mod.A.check"), "ClsCaseGlobal: {glb}");
    assert!(glb.contains("call:mod.A.run"), "ClsCaseGlobal: {glb}");

    let cpat = deps_of(src, "ClsCaseClassPat");
    assert!(cpat.contains("import:mod.A"), "ClsCaseClassPat: {cpat}");
    assert!(cpat.contains("call:*.check"), "ClsCaseClassPat: {cpat}");
    assert!(cpat.contains("call:*.run"), "ClsCaseClassPat: {cpat}");
    assert!(
        !cpat.contains("call:mod.A.run"),
        "ClsCaseClassPat leaked into body: {cpat}"
    );
}

#[test]
fn class_parenthesized_and_multi_target_del_skips_local_idents_only() {
    // #16: `del (a)`, `del ((a))`, `del a, b`, `del (a, [b])` in class bodies delete local class
    // names and must not emit spurious `import:` deps, while `del (mod.attr)`, `del (mod[a])`,
    // and `global a, b; del (a, [b])` still evaluate their targets.
    let src = concat!(
        "import a, b, mod\n",
        "class ClsBareDel:\n",
        "    del a\n",
        "class ClsParenDel:\n",
        "    del (a)\n",
        "class ClsDoubleParenDel:\n",
        "    del ((a))\n",
        "class ClsMultiDel:\n",
        "    del a, b\n",
        "class ClsNestedDel:\n",
        "    del (a, [b])\n",
        "class ClsAttrDel:\n",
        "    del (mod.attr)\n",
        "class ClsSubscriptDel:\n",
        "    del (mod[a])\n",
        "class ClsGlobalParenDel:\n",
        "    global a, b\n",
        "    del (a, [b])\n",
    );

    for sel in [
        "ClsBareDel",
        "ClsParenDel",
        "ClsDoubleParenDel",
        "ClsMultiDel",
        "ClsNestedDel",
    ] {
        assert_eq!(deps_of(src, sel), "", "{sel} emitted spurious del import");
    }
    assert_eq!(deps_of(src, "ClsAttrDel"), "import:mod");
    assert_eq!(deps_of(src, "ClsSubscriptDel"), "import:a\nimport:mod");
    assert_eq!(deps_of(src, "ClsGlobalParenDel"), "import:a\nimport:b");
}

#[test]
fn generic_methods_in_large_class_charge_lazy_timeline_once() {
    // #16: 1_500 class vars + 1_500 generic methods must not re-charge the entire class timeline
    // per generic method and trip the 2_000_000 visit budget.
    let n = 1_500usize;
    let mut src = String::from("class C:\n");
    for i in 0..n {
        writeln!(src, "    v{i} = {i}").unwrap();
    }
    for i in 0..n {
        writeln!(src, "    def f{i}[T](self):\n        pass").unwrap();
    }

    let tree = parse_source(LanguageId::Python, &src).unwrap();
    let parsed = ParsedSource::new(LanguageId::Python, src, tree);
    let start = Instant::now();
    let deps = extract_from_tree_cached(&parsed, Some("C"), SliceKind::Deps, "C")
        .unwrap()
        .canonical;
    let elapsed = start.elapsed();

    assert_eq!(deps, "");
    assert!(
        elapsed.as_secs_f64() < 2.0,
        "large generic class took too long: {elapsed:?}"
    );
}

#[test]
fn parenthesized_with_as_clauses_shadow_inside_and_after_in_class_body() {
    // #17: parenthesized `with` clauses (single, trailing comma, multi-item, tuple target) must
    // shadow their `as` targets both inside the `with` body and in statements after it.
    let src = concat!(
        "from mod import x, y\n",
        "class CSingle:\n",
        "    with (ctx() as x):\n",
        "        inside = x()\n",
        "    after = x()\n",
        "class CTrailing:\n",
        "    with (ctx() as x,):\n",
        "        inside = x()\n",
        "    after = x()\n",
        "class CMulti:\n",
        "    with (a() as x, b() as y):\n",
        "        inside = (x(), y())\n",
        "    after = (x(), y())\n",
        "class CTupleTarget:\n",
        "    with (ctx() as (x, y)):\n",
        "        inside = (x(), y())\n",
        "    after = (x(), y())\n",
        "class CSelfRefInExpr:\n",
        "    with (ctx(x) as x):\n",
        "        inside = x()\n",
        "    after = x()\n",
    );

    for cls in ["CSingle", "CTrailing"] {
        let after = deps_of(src, &format!("{cls}.after"));
        assert_eq!(after, "call:x", "{cls}.after leaked mod.x: {after}");
        let whole = deps_of(src, cls);
        assert!(whole.contains("call:x"), "{cls}: {whole}");
        assert!(!whole.contains("mod.x"), "{cls} leaked mod.x: {whole}");
    }
    let tuple_after = deps_of(src, "CTupleTarget.after");
    assert_eq!(
        tuple_after, "call:x\ncall:y",
        "CTupleTarget.after leaked mod: {tuple_after}"
    );
    let tuple_whole = deps_of(src, "CTupleTarget");
    assert!(
        tuple_whole.contains("call:x") && tuple_whole.contains("call:y"),
        "CTupleTarget: {tuple_whole}"
    );
    assert!(
        !tuple_whole.contains("mod.x") && !tuple_whole.contains("mod.y"),
        "CTupleTarget leaked mod: {tuple_whole}"
    );
    // #39: in `with (a() as x, b() as y):`, `x` is unconditionally shadowed while `y` is
    // conditional after the `with` (1st CM `__exit__` can suppress an exception from `b()`).
    assert_eq!(
        deps_of(src, "CMulti.after"),
        "call:mod.y\ncall:x\nimport:mod.y"
    );
    let multi_whole = deps_of(src, "CMulti");
    assert!(
        multi_whole.contains("call:x")
            && multi_whole.contains("call:y")
            && multi_whole.contains("call:mod.y")
            && multi_whole.contains("import:mod.y"),
        "CMulti: {multi_whole}"
    );
    assert!(
        !multi_whole.contains("mod.x"),
        "CMulti leaked mod.x: {multi_whole}"
    );
    let self_ref_after = deps_of(src, "CSelfRefInExpr.after");
    assert_eq!(self_ref_after, "call:x");
    let self_ref_whole = deps_of(src, "CSelfRefInExpr");
    assert!(
        self_ref_whole.contains("import:mod.x"),
        "CSelfRefInExpr should keep import:mod.x from ctx(x): {self_ref_whole}"
    );
    assert!(
        !self_ref_whole.contains("call:mod.x"),
        "CSelfRefInExpr leaked call:mod.x: {self_ref_whole}"
    );
}

#[test]
fn class_multi_target_del_applies_left_to_right_with_walrus() {
    // #26: `del X, a[X := 1]` deletes `X` before `X := 1` shadows it, while `del a[X := 1], X`
    // deletes `X` after `X := 1`.
    let src = concat!(
        "import X\n",
        "class CDelBeforeWalrus:\n",
        "    X = 0\n",
        "    del X, a[X := 1]\n",
        "    after = X.run()\n",
        "class CDelParenBeforeWalrus:\n",
        "    X = 0\n",
        "    del (X), a[X := 1]\n",
        "    after = X.run()\n",
        "class CDelAfterWalrus:\n",
        "    X = 0\n",
        "    del a[X := 1], X\n",
        "    after = X.run()\n",
    );

    for cls in ["CDelBeforeWalrus", "CDelParenBeforeWalrus"] {
        assert_eq!(
            deps_of(src, &format!("{cls}.after")),
            "call:*.run",
            "{cls}.after should see X shadowed by walrus"
        );
        let whole = deps_of(src, cls);
        assert_eq!(whole, "call:*.run", "{cls} leaked module X: {whole}");
    }
    assert_eq!(
        deps_of(src, "CDelAfterWalrus.after"),
        "call:X.run\nimport:X"
    );
    let after_whole = deps_of(src, "CDelAfterWalrus");
    assert!(after_whole.contains("call:X.run"), "{after_whole}");
    assert!(after_whole.contains("import:X"), "{after_whole}");
}

#[test]
fn class_global_and_nonlocal_del_clears_prior_conditional_imports() {
    // #27: `del x` on a `global`/`nonlocal` name clears earlier conditional imports of `x`
    // while keeping `global`/`nonlocal` semantics and later conditional imports intact.
    let src = concat!(
        "class CGlobalCond:\n",
        "    global x\n",
        "    if True:\n",
        "        import mod_b as x\n",
        "    del x\n",
        "    y = x.run()\n",
        "class CGlobalUncond:\n",
        "    global x\n",
        "    import mod_b as x\n",
        "    del x\n",
        "    y = x.run()\n",
        "class CGlobalAfterDel:\n",
        "    global x\n",
        "    if True:\n",
        "        import mod_a as x\n",
        "    del x\n",
        "    if True:\n",
        "        import mod_b as x\n",
        "    y = x.run()\n",
        "def outer_nonlocal():\n",
        "    x = 1\n",
        "    class CNonlocal:\n",
        "        nonlocal x\n",
        "        if True:\n",
        "            import mod_b as x\n",
        "        del x\n",
        "        y = x.run()\n",
        "    return CNonlocal\n",
    );

    assert_eq!(deps_of(src, "CGlobalCond.y"), "call:*.run");
    assert_eq!(deps_of(src, "CGlobalUncond.y"), "call:*.run");
    assert_eq!(
        deps_of(src, "CGlobalAfterDel.y"),
        "call:mod_b.run\nimport:mod_b"
    );
    let c_global = deps_of(src, "CGlobalCond");
    assert!(
        !c_global.contains("call:mod_b.run"),
        "CGlobalCond leaked deleted mod_b: {c_global}"
    );
    let outer = deps_of(src, "outer_nonlocal");
    assert!(
        !outer.contains("call:mod_b.run"),
        "outer_nonlocal leaked deleted mod_b: {outer}"
    );
}

#[test]
fn nested_class_except_clears_outer_overlay_without_leaking_across_classes() {
    // #28: exiting an inner `except ... as e` runs `del e`, clearing enclosing handler/case
    // `ClassOverlay` bindings for `e` while preserving non-matching aliases and outer classes.
    let src = concat!(
        "from mod import e\n",
        "class CNestedExcept:\n",
        "    try:\n",
        "        raise RuntimeError()\n",
        "    except RuntimeError as e:\n",
        "        try:\n",
        "            raise ValueError()\n",
        "        except ValueError as e:\n",
        "            pass\n",
        "        y = e()\n",
        "class CNestedExceptStar:\n",
        "    try:\n",
        "        raise RuntimeError()\n",
        "    except RuntimeError as e:\n",
        "        try:\n",
        "            raise ValueError()\n",
        "        except* ValueError as e:\n",
        "            pass\n",
        "        y = e()\n",
        "class CCaseThenExcept:\n",
        "    match 1:\n",
        "        case e:\n",
        "            try:\n",
        "                raise ValueError()\n",
        "            except ValueError as e:\n",
        "                pass\n",
        "            y = e()\n",
        "class CDifferentInnerAlias:\n",
        "    try:\n",
        "        raise RuntimeError()\n",
        "    except RuntimeError as e:\n",
        "        try:\n",
        "            raise ValueError()\n",
        "        except ValueError as other:\n",
        "            pass\n",
        "        y = e()\n",
        "class CNestedClassIsolated:\n",
        "    try:\n",
        "        raise RuntimeError()\n",
        "    except RuntimeError as e:\n",
        "        class Inner:\n",
        "            try:\n",
        "                raise ValueError()\n",
        "            except ValueError as e:\n",
        "                pass\n",
        "        y = e()\n",
    );

    for cls in ["CNestedExcept", "CNestedExceptStar", "CCaseThenExcept"] {
        let d = deps_of(src, cls);
        assert!(
            d.contains("import:mod.e"),
            "{cls} dropped import:mod.e: {d}"
        );
        assert!(d.contains("call:mod.e"), "{cls} dropped call:mod.e: {d}");
    }
    for cls in ["CDifferentInnerAlias", "CNestedClassIsolated"] {
        let d = deps_of(src, cls);
        assert!(
            !d.contains("mod.e"),
            "{cls} should keep outer except alias e shadowed: {d}"
        );
    }
}

#[test]
fn pass48_35_cond_del_and_except_exit_unshadow_and_demote_class_bindings() {
    let src = concat!(
        "from mod import e\n",
        "class C1:\n",
        "    e = 1\n",
        "    try:\n",
        "        raise ValueError()\n",
        "    except ValueError as e:\n",
        "        pass\n",
        "    y = e()\n",
        "class C1Star:\n",
        "    e = 1\n",
        "    try:\n",
        "        raise ValueError()\n",
        "    except* ValueError as e:\n",
        "        pass\n",
        "    y = e()\n",
        "class C2:\n",
        "    e = 1\n",
        "    if cond:\n",
        "        del e\n",
        "    y = e()\n",
        "class C3:\n",
        "    import other as e\n",
        "    if cond:\n",
        "        del e\n",
        "    y = e()\n",
        "class C4ExceptImport:\n",
        "    import other as e\n",
        "    try:\n",
        "        raise ValueError()\n",
        "    except ValueError as e:\n",
        "        pass\n",
        "    y = e()\n",
        "class CReshadowed:\n",
        "    e = 1\n",
        "    if cond:\n",
        "        del e\n",
        "    e = 2\n",
        "    y = e()\n",
    );

    for cls in ["C1", "C1Star", "C2"] {
        for sel in [cls.to_owned(), format!("{cls}.y")] {
            let d = deps_of(src, &sel);
            assert!(
                d.contains("import:mod.e"),
                "{sel} missing import:mod.e: {d}"
            );
            assert!(d.contains("call:mod.e"), "{sel} missing call:mod.e: {d}");
        }
    }
    for cls in ["C3", "C4ExceptImport"] {
        for sel in [cls.to_owned(), format!("{cls}.y")] {
            let d = deps_of(src, &sel);
            for expected in ["import:mod.e", "call:mod.e", "import:other", "call:other"] {
                assert!(d.contains(expected), "{sel} missing {expected}: {d}");
            }
        }
    }
    assert_eq!(deps_of(src, "CReshadowed.y"), "call:e");
}

#[test]
fn pass48_36_class_overlay_allows_del_and_inline_import() {
    let src = concat!(
        "from mod import A\n",
        "class CCaseDel:\n",
        "    match 1:\n",
        "        case A:\n",
        "            del A\n",
        "            y = A.run()\n",
        "class CExceptDel:\n",
        "    try:\n",
        "        raise ValueError()\n",
        "    except ValueError as A:\n",
        "        del A\n",
        "        y = A.run()\n",
        "class CExceptStarDel:\n",
        "    try:\n",
        "        raise ValueError()\n",
        "    except* ValueError as A:\n",
        "        del A\n",
        "        y = A.run()\n",
        "class CCaseImport:\n",
        "    match 1:\n",
        "        case A:\n",
        "            import math as A\n",
        "            y = A.sqrt(16)\n",
        "class CExceptImport:\n",
        "    try:\n",
        "        raise ValueError()\n",
        "    except ValueError as A:\n",
        "        import math as A\n",
        "        y = A.sqrt(16)\n",
        "class CExceptStarImport:\n",
        "    try:\n",
        "        raise ValueError()\n",
        "    except* ValueError as A:\n",
        "        import math as A\n",
        "        y = A.sqrt(16)\n",
    );

    for cls in ["CCaseDel", "CExceptDel", "CExceptStarDel"] {
        let d = deps_of(src, cls);
        assert!(d.contains("import:mod.A"), "{cls}: {d}");
        assert!(d.contains("call:mod.A.run"), "{cls}: {d}");
    }
    for cls in ["CCaseImport", "CExceptImport", "CExceptStarImport"] {
        let d = deps_of(src, cls);
        assert!(d.contains("import:math"), "{cls}: {d}");
        assert!(d.contains("call:math.sqrt"), "{cls}: {d}");
        assert!(!d.contains("mod.A"), "{cls} leaked shadowed mod.A: {d}");
        assert!(
            !d.contains("call:*.sqrt"),
            "{cls} leaked wildcard *.sqrt: {d}"
        );
    }
}

#[test]
fn pass48_37_41_pep695_type_alias_class_frame_and_type_param_precedence() {
    let src = concat!(
        "from mod import secret, T\n",
        "class CTa1:\n",
        "    type A = (lambda: secret())()\n",
        "    secret = 1\n",
        "class CTa2:\n",
        "    type A = [secret() for _ in [1]]\n",
        "    secret = 1\n",
        "class C4:\n",
        "    type A[T] = T\n",
        "    import math as T\n",
        "class C4Unbound:\n",
        "    type A[T] = T\n",
        "class CCombo:\n",
        "    type A[T] = (T, (lambda: (T, secret()))(), [secret() for _ in [1]])\n",
        "    import math as T\n",
        "    secret = 1\n",
    );

    for cls in ["CTa1", "CTa2"] {
        for sel in [cls.to_owned(), format!("{cls}.A")] {
            let d = deps_of(src, &sel);
            assert!(d.contains("import:mod.secret"), "{sel}: {d}");
            assert!(d.contains("call:mod.secret"), "{sel}: {d}");
        }
    }
    for sel in ["C4", "C4.A"] {
        assert_eq!(deps_of(src, sel), "import:math", "{sel}");
    }
    for sel in ["C4Unbound", "C4Unbound.A"] {
        assert_eq!(deps_of(src, sel), "", "{sel} leaked outer mod.T");
    }
    for sel in ["CCombo", "CCombo.A"] {
        let d = deps_of(src, sel);
        assert!(d.contains("import:math"), "{sel}: {d}");
        assert!(d.contains("import:mod.secret"), "{sel}: {d}");
        assert!(d.contains("call:mod.secret"), "{sel}: {d}");
        assert!(!d.contains("mod.T"), "{sel} leaked outer mod.T: {d}");
    }
}

#[test]
fn pass48_39_with_statement_body_and_second_item_are_conditional_in_class() {
    let src = concat!(
        "from mod import secret\n",
        "class CWith1:\n",
        "    with suppress(ValueError):\n",
        "        may_fail()\n",
        "        secret = 1\n",
        "    y = secret.run()\n",
        "class CWith3:\n",
        "    with suppress(ValueError), may_fail() as secret:\n",
        "        pass\n",
        "    y = secret.run()\n",
        "class CWithParenSecond:\n",
        "    with (suppress(ValueError), may_fail() as secret):\n",
        "        inside = secret.inner()\n",
        "    y = secret.run()\n",
    );

    for cls in ["CWith1", "CWith3", "CWithParenSecond"] {
        for sel in [cls.to_owned(), format!("{cls}.y")] {
            let d = deps_of(src, &sel);
            assert!(d.contains("import:mod.secret"), "{sel}: {d}");
            assert!(d.contains("call:mod.secret.run"), "{sel}: {d}");
        }
    }
    // Inside `with (suppress(...), may_fail() as secret):`, `secret` is bound via ClassOverlay.
    let paren = deps_of(src, "CWithParenSecond");
    assert!(
        !paren.contains("call:mod.secret.inner"),
        "CWithParenSecond leaked mod.secret inside with body: {paren}"
    );
}

#[test]
fn pass48_42_split_depth_del_fails_closed_consistently_for_class_and_member() {
    use crate::errors::ClaimLockError;
    use crate::models::IssueKind;

    let half = 180usize;
    let src = format!(
        "from mod import secret\nclass CDeepDel:\n    del {0}a[{0}(secret := 1){1}]{1}\n    after = secret.run()\n",
        "(".repeat(half),
        ")".repeat(half),
    );
    let tree = parse_source(LanguageId::Python, &src).unwrap();
    let parsed = ParsedSource::new(LanguageId::Python, src, tree);
    for sel in ["CDeepDel", "CDeepDel.after"] {
        let err = extract_from_tree_cached(&parsed, Some(sel), SliceKind::Deps, sel).unwrap_err();
        assert!(
            matches!(
                err,
                ClaimLockError::TargetResolution {
                    kind: IssueKind::Broken,
                    ref detail,
                    ..
                } if detail.contains("AST nesting depth exceeds limit of 256")
            ),
            "{sel}: expected MAX_AST_DEPTH error, got {err:?}"
        );
    }
}
