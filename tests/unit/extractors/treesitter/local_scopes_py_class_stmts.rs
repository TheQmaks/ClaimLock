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
fn class_short_circuit_and_eval_order_preserve_outer_imports() {
    let src = concat!(
        "from mod import secret, s_or, s_t1, s_t2, s_cond, s_cmp, s_assert, s_comp, s_cbody, x\n",
        "class CAnd:\n",
        "    _ = False and (secret := 1)\n",
        "    y = secret.run()\n",
        "class COr:\n",
        "    _ = True or (s_or := 1)\n",
        "    y = s_or.run()\n",
        "class CTern:\n",
        "    _ = (s_t1 := 1) if cond else (s_t2 := 2)\n",
        "    y = (s_t1.run(), s_t2.run())\n",
        "class CTernCondFirst:\n",
        "    y = s_cond.run() if (s_cond := 1) else 0\n",
        "    after = s_cond.run()\n",
        "class CChainCmp:\n",
        "    _ = a < b < (s_cmp := 1)\n",
        "    y = s_cmp.run()\n",
        "class CAssertMsg:\n",
        "    assert cond, (s_assert := 1)\n",
        "    y = s_assert.run()\n",
        "class CComp:\n",
        "    _ = [v for v in items if (s_comp := 1)]\n",
        "    _ = [(s_cbody := v) for v in items]\n",
        "    y = (s_comp.run(), s_cbody.run())\n",
        "class CEvalOrder:\n",
        "    y = a[x := 1] = x.run()\n",
        "    after = x.run()\n",
    );
    for (cls, sym) in [
        ("CAnd", "secret"),
        ("COr", "s_or"),
        ("CChainCmp", "s_cmp"),
        ("CAssertMsg", "s_assert"),
    ] {
        for sel in [cls.to_owned(), format!("{cls}.y")] {
            let d = deps_of(src, &sel);
            assert!(d.contains(&format!("import:mod.{sym}")), "{sel}: {d}");
            assert!(d.contains(&format!("call:mod.{sym}.run")), "{sel}: {d}");
        }
    }
    for sel in ["CTern", "CTern.y"] {
        let d = deps_of(src, sel);
        for sym in ["s_t1", "s_t2"] {
            assert!(d.contains(&format!("import:mod.{sym}")), "{sel}: {d}");
            assert!(d.contains(&format!("call:mod.{sym}.run")), "{sel}: {d}");
        }
    }
    for sel in ["CTernCondFirst", "CTernCondFirst.y", "CTernCondFirst.after"] {
        let d = deps_of(src, sel);
        assert!(!d.contains("mod.s_cond"), "{sel} leaked mod.s_cond: {d}");
    }
    for sel in ["CComp", "CComp.y"] {
        let d = deps_of(src, sel);
        for sym in ["s_comp", "s_cbody"] {
            assert!(d.contains(&format!("import:mod.{sym}")), "{sel}: {d}");
            assert!(d.contains(&format!("call:mod.{sym}.run")), "{sel}: {d}");
        }
    }
    for sel in ["CEvalOrder", "CEvalOrder.y"] {
        let d = deps_of(src, sel);
        assert!(d.contains("import:mod.x"), "{sel}: {d}");
        assert!(d.contains("call:mod.x.run"), "{sel}: {d}");
    }
    assert_eq!(deps_of(src, "CEvalOrder.after"), "call:*.run");
}

#[test]
fn wide_python_class_with_uses_single_overlay_and_scales_linearly() {
    use std::fmt::Write as _;
    use std::time::Instant;

    let width = 2_000usize;
    let mut src = String::from("from mod import cm\nclass C:\n    with (");
    for i in 0..width {
        if i > 0 {
            src.push_str(", ");
        }
        write!(src, "cm() as v{i}").unwrap();
    }
    src.push_str("):\n        pass\n");

    let tree = parse_source(LanguageId::Python, &src).unwrap();
    let parsed = ParsedSource::new(LanguageId::Python, src, tree);
    let start = Instant::now();
    let deps = extract_from_tree_cached(&parsed, Some("C"), SliceKind::Deps, "C")
        .unwrap()
        .canonical;
    let elapsed = start.elapsed();

    assert_eq!(deps, "call:mod.cm\nimport:mod.cm");
    assert!(
        elapsed.as_secs_f64() < 8.0,
        "W={width} class with_statement took too long: {elapsed:?}"
    );
}

#[test]
fn class_multi_item_with_overlay_shadows_subsequent_items_without_leaking_after() {
    let src = concat!(
        "from mod import v0, v1, v2\n",
        "class CChain:\n",
        "    with (cm0() as v0, cm1(v0) as v1, cm2(v1) as v2):\n",
        "        inside = (v0.in_(), v1.in_(), v2.in_())\n",
        "class CChainAfter:\n",
        "    with (cm0(v0) as v0, cm1(v0, v1) as v1, cm2(v0, v1, v2) as v2):\n",
        "        inside = (v0.in_(), v1.in_(), v2.in_())\n",
        "    after = (v0.after(), v1.after(), v2.after())\n",
    );

    let chain = deps_of(src, "CChain");
    for forbidden in ["mod.v0", "mod.v1", "mod.v2"] {
        assert!(
            !chain.contains(forbidden),
            "CChain leaked {forbidden}: {chain}"
        );
    }

    let chain_after_whole = deps_of(src, "CChainAfter");
    for expected in [
        "import:mod.v0",
        "import:mod.v1",
        "import:mod.v2",
        "call:mod.v1.after",
        "call:mod.v2.after",
    ] {
        assert!(
            chain_after_whole.contains(expected),
            "CChainAfter missing {expected}: {chain_after_whole}"
        );
    }
    for forbidden in [
        "call:mod.v0.in_",
        "call:mod.v1.in_",
        "call:mod.v2.in_",
        "call:mod.v0.after",
    ] {
        assert!(
            !chain_after_whole.contains(forbidden),
            "CChainAfter leaked {forbidden}: {chain_after_whole}"
        );
    }
    assert_eq!(
        deps_of(src, "CChainAfter.after"),
        "call:*.after\ncall:mod.v1.after\ncall:mod.v2.after\nimport:mod.v1\nimport:mod.v2"
    );
}

#[test]
fn class_multi_item_with_overlay_supports_nesting_body_del_and_globals() {
    let src = concat!(
        "from mod import v0, v1, v2, v3\n",
        "class CNestedWith:\n",
        "    with (cm0() as v0, cm1(v0) as v1):\n",
        "        with (cm2(v1) as v2, cm3(v2) as v3):\n",
        "            inside = (v0.in_(), v1.in_(), v2.in_(), v3.in_())\n",
        "        mid = (v0.mid(), v1.mid(), v2.mid(), v3.mid())\n",
        "    after = (v0.after(), v1.after(), v2.after(), v3.after())\n",
        "class CWithBodyDel:\n",
        "    with (cm0() as v0, cm1() as v1, cm2() as v2):\n",
        "        del v1\n",
        "        inside = (v1.in_(), v2.in_())\n",
        "class CWithGlobal:\n",
        "    global v1\n",
        "    with (cm0() as v0, cm1() as v1, cm2(v1) as v2):\n",
        "        inside = (v1.in_(), v2.in_())\n",
    );

    let nested = deps_of(src, "CNestedWith");
    for expected in [
        "call:mod.v2.mid",
        "call:mod.v3.mid",
        "call:mod.v1.after",
        "call:mod.v2.after",
        "call:mod.v3.after",
    ] {
        assert!(
            nested.contains(expected),
            "CNestedWith missing {expected}: {nested}"
        );
    }
    for forbidden in [
        "mod.v0",
        "call:mod.v1.in_",
        "call:mod.v2.in_",
        "call:mod.v3.in_",
        "call:mod.v1.mid",
    ] {
        assert!(
            !nested.contains(forbidden),
            "CNestedWith leaked {forbidden}: {nested}"
        );
    }

    let body_del = deps_of(src, "CWithBodyDel");
    assert!(
        body_del.contains("import:mod.v1") && body_del.contains("call:mod.v1.in_"),
        "CWithBodyDel failed to unshadow v1: {body_del}"
    );
    assert!(
        !body_del.contains("mod.v2"),
        "CWithBodyDel leaked v2: {body_del}"
    );

    let glb = deps_of(src, "CWithGlobal");
    assert!(
        glb.contains("import:mod.v1") && glb.contains("call:mod.v1.in_"),
        "CWithGlobal shadowed global v1: {glb}"
    );
    assert!(!glb.contains("mod.v2"), "CWithGlobal leaked v2: {glb}");
}
