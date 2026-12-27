use std::fmt::Write as _;
use std::time::Instant;

use crate::errors::ClaimLockError;
use crate::extractors::languages::{LanguageId, parse_source};
use crate::extractors::treesitter::{ParsedSource, extract_from_tree_cached};
use crate::models::{IssueKind, SliceKind};

fn deps_of(src: &str, selector: &str) -> String {
    let tree = parse_source(LanguageId::Python, src).unwrap();
    let parsed = ParsedSource::new(LanguageId::Python, src.to_owned(), tree);
    extract_from_tree_cached(&parsed, Some(selector), SliceKind::Deps, selector)
        .unwrap()
        .canonical
}

#[test]
fn cond_imports_repeated_calls_scale_linearly() {
    // #3: K=2_000 conditional imports x M=1_000 repeated s.run() must run in O(K + M), not O(M * K^2).
    let k = 2_000usize;
    let m = 1_000usize;
    let mut src = String::from("class C:\n");
    for i in 0..k {
        writeln!(src, "    if cond:\n        import mod{i} as s").unwrap();
    }
    for j in 0..m {
        writeln!(src, "    x{j} = s.run()").unwrap();
    }

    let tree = parse_source(LanguageId::Python, &src).unwrap();
    let parsed = ParsedSource::new(LanguageId::Python, src, tree);
    let start = Instant::now();
    let deps = extract_from_tree_cached(&parsed, Some("C"), SliceKind::Deps, "C")
        .unwrap()
        .canonical;
    let elapsed = start.elapsed();

    assert!(deps.contains("import:mod0"), "missing import:mod0");
    assert!(
        deps.contains(&format!("import:mod{}", k - 1)),
        "missing last import"
    );
    assert!(deps.contains("call:mod0.run"), "missing call:mod0.run");
    assert!(
        deps.contains(&format!("call:mod{}.run", k - 1)),
        "missing last call"
    );
    assert!(
        !deps.contains("call:*.run"),
        "cache hit must still suppress wildcard call:*.run"
    );
    assert!(
        elapsed.as_secs_f64() < 2.0,
        "K={k} x M={m} repeated cond_imports took too long: {elapsed:?}"
    );
}

#[test]
fn cond_imports_distinct_methods_trip_extraction_budget() {
    // #3: distinct suffixes K * M must charge ExtractionBudget and fail closed cleanly.
    let k = 2_500usize;
    let m = 1_000usize;
    let mut src = String::from("class C:\n");
    for i in 0..k {
        writeln!(src, "    if cond:\n        import mod{i} as s").unwrap();
    }
    for j in 0..m {
        writeln!(src, "    x{j} = s.m{j}()").unwrap();
    }

    let tree = parse_source(LanguageId::Python, &src).unwrap();
    let parsed = ParsedSource::new(LanguageId::Python, src, tree);
    let err = extract_from_tree_cached(&parsed, Some("C"), SliceKind::Deps, "C").unwrap_err();
    assert!(
        matches!(
            err,
            ClaimLockError::TargetResolution {
                kind: IssueKind::Broken,
                ref detail,
                ..
            } if detail.contains("AST extraction exceeds maximum")
        ),
        "expected ExtractionBudget failure for K*M distinct methods, got: {err:?}"
    );
}

#[test]
fn cond_imports_mid_class_updates_sibling_classes_and_paren_dotted_refs() {
    let src = concat!(
        "class MidClass:\n",
        "    if cond:\n",
        "        import mod_a as s\n",
        "    x1 = s.run()\n",
        "    if cond:\n",
        "        import mod_b as s\n",
        "    x2 = s.run()\n",
        "def outer_siblings():\n",
        "    class C1:\n",
        "        if cond:\n",
        "            import pkg_one as s\n",
        "        x = s.go()\n",
        "    class C2:\n",
        "        if cond:\n",
        "            import pkg_two as s\n",
        "        x = s.go()\n",
        "    return (C1, C2)\n",
        "class CondParenDot:\n",
        "    if cond:\n",
        "        import urllib.request\n",
        "    y = (urllib).request.urlopen(url)\n",
        "    z = ((urllib).request).urlopen(url)\n",
        "class BareCondCall:\n",
        "    if cond:\n",
        "        from pkg_call import fn as f\n",
        "    a = f()\n",
        "    b = f()\n",
    );

    let mid = deps_of(src, "MidClass");
    for expected in [
        "import:mod_a",
        "import:mod_b",
        "call:mod_a.run",
        "call:mod_b.run",
    ] {
        assert!(mid.contains(expected), "MidClass missing {expected}: {mid}");
    }
    assert!(!mid.contains("call:*.run"), "MidClass leaked *.run: {mid}");

    let sib = deps_of(src, "outer_siblings");
    for expected in [
        "import:pkg_one",
        "import:pkg_two",
        "call:pkg_one.go",
        "call:pkg_two.go",
    ] {
        assert!(
            sib.contains(expected),
            "outer_siblings missing {expected}: {sib}"
        );
    }

    // #17: parenthesized dotted receivers inside conditional class imports keep submodule precision.
    for sel in ["CondParenDot", "CondParenDot.y", "CondParenDot.z"] {
        let d = deps_of(src, sel);
        assert!(
            d.contains("import:urllib.request"),
            "{sel} lost submodule import precision: {d}"
        );
        assert!(
            d.contains("call:urllib.request.urlopen"),
            "{sel} missing call:urllib.request.urlopen: {d}"
        );
    }

    let bare = deps_of(src, "BareCondCall");
    assert!(bare.contains("import:pkg_call.fn"), "BareCondCall: {bare}");
    assert!(bare.contains("call:pkg_call.fn"), "BareCondCall: {bare}");
}

#[test]
fn cond_bare_call_cache_respects_builtin_noise_shadowing() {
    // #14: builtin-noise shadowing depends on call-site scope regardless of statement order.
    let src_noise = concat!(
        "class CUnshadowThenShadow:\n",
        "    if True:\n",
        "        import print as f\n",
        "    a = f()\n",
        "    match 1:\n",
        "        case print:\n",
        "            b = f()\n",
        "class CShadowThenUnshadow:\n",
        "    if True:\n",
        "        import print as f\n",
        "    match 1:\n",
        "        case print:\n",
        "            b = f()\n",
        "    a = f()\n",
        "class CAssignShadowLater:\n",
        "    if True:\n",
        "        import print as f\n",
        "    a = f()\n",
        "    print = 1\n",
        "    b = f()\n",
        "class CNeverShadowed:\n",
        "    if True:\n",
        "        import print as f\n",
        "    a = f()\n",
    );
    for sel in [
        "CUnshadowThenShadow",
        "CShadowThenUnshadow",
        "CAssignShadowLater",
    ] {
        let d = deps_of(src_noise, sel);
        assert!(d.contains("call:print"), "{sel} dropped call:print: {d}");
        assert!(
            d.contains("import:print"),
            "{sel} missing import:print: {d}"
        );
    }
    let never = deps_of(src_noise, "CNeverShadowed");
    assert!(
        !never.contains("call:print"),
        "CNeverShadowed should filter unshadowed builtin noise: {never}"
    );
}

#[test]
fn cond_bare_call_cache_respects_wildcard_unshadowing() {
    // #14 wildcard variant: shadowing `foo` inside `case foo:` or before `del foo` must not
    // suppress `import:wc.*` when `f()` is later called where `foo` is unshadowed.
    let src_wc_case_first = concat!(
        "from wc import *\n",
        "class C:\n",
        "    f = 1\n",
        "    if True:\n",
        "        import foo as f\n",
        "    match 1:\n",
        "        case foo:\n",
        "            a = f()\n",
        "    b = f()\n",
    );
    let src_wc_case_second = concat!(
        "from wc import *\n",
        "class C:\n",
        "    f = 1\n",
        "    if True:\n",
        "        import foo as f\n",
        "    b = f()\n",
        "    match 1:\n",
        "        case foo:\n",
        "            a = f()\n",
    );
    let src_wc_del = concat!(
        "from wc import *\n",
        "class C:\n",
        "    f = 1\n",
        "    if True:\n",
        "        import foo as f\n",
        "    foo = 1\n",
        "    a = f()\n",
        "    del foo\n",
        "    b = f()\n",
    );
    let src_wc_only_shadowed = concat!(
        "from wc import *\n",
        "class C:\n",
        "    f = 1\n",
        "    if True:\n",
        "        import foo as f\n",
        "    match 1:\n",
        "        case foo:\n",
        "            a = f()\n",
    );
    for (label, src) in [
        ("case_first", src_wc_case_first),
        ("case_second", src_wc_case_second),
        ("del_unshadow", src_wc_del),
    ] {
        let d = deps_of(src, "C");
        assert!(
            d.contains("import:wc.*"),
            "{label} dropped import:wc.*: {d}"
        );
        assert!(d.contains("call:foo"), "{label} missing call:foo: {d}");
    }
    let only_shadowed = deps_of(src_wc_only_shadowed, "C");
    assert!(
        !only_shadowed.contains("import:wc.*"),
        "only_shadowed falsely emitted import:wc.*: {only_shadowed}"
    );
}

#[test]
fn cond_bare_calls_repeated_in_same_scope_scale_linearly() {
    let k = 2_000usize;
    let m = 1_000usize;
    let mut src = String::from("class C:\n");
    for i in 0..k {
        writeln!(src, "    if cond:\n        import mod{i} as f").unwrap();
    }
    for j in 0..m {
        writeln!(src, "    x{j} = f()").unwrap();
    }

    let tree = parse_source(LanguageId::Python, &src).unwrap();
    let parsed = ParsedSource::new(LanguageId::Python, src, tree);
    let start = Instant::now();
    let deps = extract_from_tree_cached(&parsed, Some("C"), SliceKind::Deps, "C")
        .unwrap()
        .canonical;
    let elapsed = start.elapsed();

    assert!(deps.contains("call:mod0"), "missing call:mod0");
    assert!(
        deps.contains(&format!("call:mod{}", k - 1)),
        "missing last call"
    );
    assert!(
        elapsed.as_secs_f64() < 2.0,
        "K={k} x M={m} repeated bare cond_imports took too long: {elapsed:?}"
    );
}

#[test]
fn cond_imports_parts_respects_class_cleared_dotted_roots() {
    // #15: shadowing root `pkg` via walrus clears prior conditional dotted imports `pkg.sub` / `a.b.c`.
    let src = concat!(
        "class C:\n",
        "    if True:\n",
        "        import pkg.sub\n",
        "    a = ((pkg := 1), pkg.sub.fn())\n",
        "class CDeep:\n",
        "    if True:\n",
        "        import a.b.c\n",
        "    x = ((a := 1), a.b.c.fn())\n",
        "class CBeforeAfter:\n",
        "    if True:\n",
        "        import pkg.sub\n",
        "    a = (pkg.sub.before(), (pkg := 1), pkg.sub.after())\n",
    );

    assert_eq!(deps_of(src, "C.a"), "call:*.fn");
    assert_eq!(deps_of(src, "CDeep.x"), "call:*.fn");

    let ba = deps_of(src, "CBeforeAfter.a");
    assert!(ba.contains("call:pkg.sub.before"), "CBeforeAfter.a: {ba}");
    assert!(ba.contains("import:pkg.sub"), "CBeforeAfter.a: {ba}");
    assert!(ba.contains("call:*.after"), "CBeforeAfter.a: {ba}");
    assert!(
        !ba.contains("call:pkg.sub.after"),
        "CBeforeAfter.a leaked post-walrus dotted cond import: {ba}"
    );
}

#[test]
fn pass48_40_module_multi_imports_scale_linearly_and_trip_budget() {
    // K=2_000 colliding module-level imports x M=1_000 repeated calls must scale in O(K + M).
    let k = 2_000usize;
    let m = 1_000usize;
    let mut src = String::new();
    for i in 0..k {
        writeln!(src, "if cond:\n    import mod{i} as json").unwrap();
    }
    src.push_str("def parse(data):\n");
    for j in 0..m {
        writeln!(src, "    x{j} = json.loads(data)").unwrap();
    }
    src.push_str("    return x0\n");

    let tree = parse_source(LanguageId::Python, &src).unwrap();
    let parsed = ParsedSource::new(LanguageId::Python, src, tree);
    let start = Instant::now();
    let deps = extract_from_tree_cached(&parsed, Some("parse"), SliceKind::Deps, "parse")
        .unwrap()
        .canonical;
    let elapsed = start.elapsed();

    assert!(deps.contains("import:mod0"), "missing import:mod0");
    assert!(
        deps.contains(&format!("import:mod{}", k - 1)),
        "missing last import"
    );
    assert!(deps.contains("call:mod0.loads"), "missing call:mod0.loads");
    assert!(
        deps.contains(&format!("call:mod{}.loads", k - 1)),
        "missing last call"
    );
    assert!(
        elapsed.as_secs_f64() < 2.0,
        "K={k} x M={m} module multi-imports took too long: {elapsed:?}"
    );

    // Distinct methods K * M must charge ExtractionBudget and fail closed cleanly.
    let k_dos = 2_500usize;
    let mut dos_src = String::new();
    for i in 0..k_dos {
        writeln!(dos_src, "if cond:\n    import mod{i} as json").unwrap();
    }
    dos_src.push_str("def fanout(data):\n");
    for j in 0..m {
        writeln!(dos_src, "    x{j} = json.m{j}(data)").unwrap();
    }
    dos_src.push_str("    return x0\n");
    let dos_tree = parse_source(LanguageId::Python, &dos_src).unwrap();
    let dos_parsed = ParsedSource::new(LanguageId::Python, dos_src, dos_tree);
    let err = extract_from_tree_cached(&dos_parsed, Some("fanout"), SliceKind::Deps, "fanout")
        .unwrap_err();
    assert!(
        matches!(
            err,
            ClaimLockError::TargetResolution {
                kind: IssueKind::Broken,
                ref detail,
                ..
            } if detail.contains("AST extraction exceeds maximum")
        ),
        "expected ExtractionBudget failure for K*M module multi-imports, got: {err:?}"
    );
}
