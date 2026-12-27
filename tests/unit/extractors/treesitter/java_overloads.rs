use std::fmt::Write as _;
use std::time::{Duration, Instant};

use crate::extractors::languages::{LanguageId, parse_source};
use crate::extractors::treesitter::{ParsedSource, extract_from_tree_cached};
use crate::models::SliceKind;

#[test]
fn test_java_big_record_qualified_overload_resolution_caches_params_and_hoists_type_params() {
    // Arrange (Pass 39 #33): record with 1,000 params and 500 compact constructors; qualified
    // overload lookup should cache formatted params by `params.id()` and hoist type-param lookup.
    const P: usize = 1_000;
    const C: usize = 500;
    let mut src = String::from("package com.example;\npublic record BigRec<T>(");
    let mut qual_params = String::new();
    for i in 0..P {
        if i > 0 {
            src.push_str(", ");
            qual_params.push(',');
        }
        write!(src, "java.lang.String p{i}").unwrap();
        qual_params.push_str("java.lang.String");
    }
    src.push_str(") {\n");
    for _ in 0..C {
        src.push_str("    public BigRec {}\n");
    }
    src.push_str("}\n");

    let parsed = ParsedSource::new(
        LanguageId::Java,
        src.clone(),
        parse_source(LanguageId::Java, &src).unwrap(),
    );
    let sel = format!("BigRec.BigRec({qual_params})");

    // Act: expect AmbiguousTarget (500 matching compact constructors), completing fast (not O(P*C) formatting).
    let start = Instant::now();
    let err =
        extract_from_tree_cached(&parsed, Some(&sel), SliceKind::Signature, &sel).unwrap_err();
    let elapsed = start.elapsed();

    // Assert
    assert!(
        err.to_string().contains("500"),
        "expected 500 ambiguous compact constructors, got: {err}"
    );
    assert!(
        elapsed < Duration::from_millis(500),
        "qualified overload resolution on BigRec took too long: {elapsed:?}"
    );
}

#[test]
fn test_java_pass40_deep_enclosing_scope_overload_resolution_hoists_and_memoizes() {
    // Arrange (Pass 40 #2): D=28 nested classes, P=200 distinct param types, C=500 overloads.
    const D: usize = 28;
    const P: usize = 200;
    const C: usize = 500;
    let mut src = String::from("package app;\n");
    let mut qual_prefix = String::from("app");
    for d in 0..D {
        writeln!(src, "class D{d} {{").unwrap();
        if d > 0 {
            qual_prefix.push('.');
        } else {
            qual_prefix.clear();
        }
        write!(qual_prefix, "D{d}").unwrap();
    }
    let mut formal = String::new();
    let mut qual_params = String::new();
    for p in 0..P {
        if p > 0 {
            formal.push_str(", ");
            qual_params.push(',');
        }
        write!(formal, "T{p} x{p}").unwrap();
        write!(qual_params, "app.T{p}").unwrap();
    }
    for _ in 0..C {
        writeln!(src, "    void m({formal}) {{}}").unwrap();
    }
    for _ in 0..D {
        src.push_str("}\n");
    }
    let parsed = ParsedSource::new(
        LanguageId::Java,
        src.clone(),
        parse_source(LanguageId::Java, &src).unwrap(),
    );
    let sel = format!("{qual_prefix}.m({qual_params})");

    // Act
    let start = Instant::now();
    let err =
        extract_from_tree_cached(&parsed, Some(&sel), SliceKind::Signature, &sel).unwrap_err();
    let elapsed = start.elapsed();

    // Assert: O(D + C * P) completes quickly (debug builds run unoptimized tree-sitter walks).
    assert!(
        err.to_string().contains("500"),
        "expected 500 ambiguous overloads, got: {err}"
    );
    let budget = if cfg!(debug_assertions) {
        Duration::from_secs(2)
    } else {
        Duration::from_millis(250)
    };
    assert!(
        elapsed < budget,
        "D={D}, P={P}, C={C} qualified overload resolution took too long: {elapsed:?} (budget {budget:?})"
    );
}

#[test]
fn test_java_pass40_inner_member_type_shadows_outer_type_param_in_qualified_overloads() {
    // Arrange (Pass 40 #11): inner member type `T` shadows enclosing `<T>`, while an unshadowed
    // `<T>` or a closer method-level `<T>` still shadows outer types/imports.
    let src = concat!(
        "package app;\n",
        "class TestShadowT2<T> {\n",
        "    static class Inner {\n",
        "        static class T { static class Sub {} }\n",
        "        void m(T x) {}\n",
        "        void m(int x) {}\n",
        "        void sub(T.Sub x) {}\n",
        "        void sub(int x) {}\n",
        "        <T> void methodTp(T x) {}\n",
        "        void methodTp(int x) {}\n",
        "    }\n",
        "    static class NoShadow {\n",
        "        void m(T x) {}\n",
        "        void m(int x) {}\n",
        "    }\n",
        "}\n",
    );
    let parsed = ParsedSource::new(
        LanguageId::Java,
        src.to_owned(),
        parse_source(LanguageId::Java, src).unwrap(),
    );

    // Act & Assert: inner member `T` matches simple, relative, and FQN selectors unambiguously.
    for sel in [
        "TestShadowT2.Inner.m(T)",
        "TestShadowT2.Inner.m(TestShadowT2.Inner.T)",
        "TestShadowT2.Inner.m(app.TestShadowT2.Inner.T)",
    ] {
        let ev = extract_from_tree_cached(&parsed, Some(sel), SliceKind::Signature, sel).unwrap();
        assert!(ev.canonical.contains("formal_parameter"), "{sel}: {ev:?}");
        assert!(ev.snapshot.as_deref().unwrap_or("").contains("m(T x)"));
    }
    let sub_ev = extract_from_tree_cached(
        &parsed,
        Some("TestShadowT2.Inner.sub(app.TestShadowT2.Inner.T.Sub)"),
        SliceKind::Signature,
        "sub",
    )
    .unwrap();
    assert!(
        sub_ev
            .snapshot
            .as_deref()
            .unwrap_or("")
            .contains("sub(T.Sub x)")
    );
    // Wrong outer qualifier must NOT match inner `T`.
    assert!(
        extract_from_tree_cached(
            &parsed,
            Some("TestShadowT2.Inner.m(app.Other.T)"),
            SliceKind::Signature,
            "wrong",
        )
        .is_err()
    );
    // Closer method `<T>` still shadows inner member `T`, and unshadowed outer `<T>` still
    // shadows dotted FQN selectors.
    for sel in [
        "TestShadowT2.Inner.methodTp(app.TestShadowT2.Inner.T)",
        "TestShadowT2.NoShadow.m(app.TestShadowT2.T)",
    ] {
        assert!(
            extract_from_tree_cached(&parsed, Some(sel), SliceKind::Signature, sel).is_err(),
            "{sel} should not match a type parameter"
        );
    }
}

#[test]
fn test_java_pass41_qualified_param_shadowing_checked_before_exact_match() {
    // Arrange (Pass 41 #6): `c_base == u_base` must not short-circuit enclosing, single-type
    // import, or static-import shadowing of qualified parameter heads (`p.Foo` / `q.Foo`).
    let strict_cases = [
        (
            "package app;\nclass Outer {\n    static class p { static class Foo {} }\n    void f(p.Foo x) {}\n    void f(int x) {}\n}\n",
            "Outer.f(p.Foo)",
            &["Outer.f(Outer.p.Foo)", "Outer.f(app.Outer.p.Foo)"][..],
        ),
        (
            "package app;\nimport other.p;\nclass C {\n    void f(p.Foo x) {}\n    void f(int x) {}\n}\n",
            "C.f(p.Foo)",
            &["C.f(other.p.Foo)"][..],
        ),
        (
            "package app;\nimport static other.H.p;\nclass C {\n    void f(p.Foo x) {}\n    void f(int x) {}\n}\n",
            "C.f(p.Foo)",
            &["C.f(other.H.p.Foo)"][..],
        ),
        (
            "package q;\nclass p { static class Foo {} }\nclass C {\n    void f(p.Foo x) {}\n    void f(int x) {}\n}\n",
            "C.f(other.p.Foo)",
            &["C.f(p.Foo)", "C.f(q.p.Foo)"][..],
        ),
    ];

    // Act & Assert
    for (src, rejected, accepted) in strict_cases {
        let parsed = ParsedSource::new(
            LanguageId::Java,
            src.to_owned(),
            parse_source(LanguageId::Java, src).unwrap(),
        );
        assert!(
            extract_from_tree_cached(&parsed, Some(rejected), SliceKind::Signature, rejected)
                .is_err(),
            "{rejected} unexpectedly matched in:\n{src}"
        );
        for ok_sel in accepted {
            let ev = extract_from_tree_cached(&parsed, Some(ok_sel), SliceKind::Signature, ok_sel)
                .unwrap();
            assert!(ev.snapshot.as_deref().unwrap_or("").contains("f(p.Foo x)"));
        }
    }
}

#[test]
fn test_java_pass42_big_rec_wildcards_and_big_static_imports_stay_linear() {
    // Arrange (Pass 42 #2): BigRec (W=4000, P=500, C=1000) and BigStatic (S=4000, P=500, C=1000)
    const W: usize = 4_000;
    const S: usize = 4_000;
    const P: usize = 500;
    const C: usize = 1_000;

    let mut wc_src = String::from("package app;\n");
    for i in 0..W {
        writeln!(wc_src, "import w{i}.*;").unwrap();
    }
    wc_src.push_str("public record BigRec(");
    let mut wc_params = String::new();
    for p in 0..P {
        if p > 0 {
            wc_src.push_str(", ");
            wc_params.push(',');
        }
        write!(wc_src, "T{p} x{p}").unwrap();
        write!(wc_params, "w3999.T{p}").unwrap();
    }
    wc_src.push_str(") {\n");
    for _ in 0..C {
        wc_src.push_str("    public BigRec {}\n");
    }
    wc_src.push_str("}\n");

    let mut st_src = String::from("package app;\n");
    for i in 0..S {
        writeln!(st_src, "import static p{i}.Holder.Nested;").unwrap();
    }
    st_src.push_str("public record BigStatic(");
    let mut st_params = String::new();
    for p in 0..P {
        if p > 0 {
            st_src.push_str(", ");
            st_params.push(',');
        }
        write!(st_src, "Nested x{p}").unwrap();
        st_params.push_str("p3999.Holder.Nested");
    }
    st_src.push_str(") {\n");
    for _ in 0..C {
        st_src.push_str("    public BigStatic {}\n");
    }
    st_src.push_str("}\n");

    let wc_parsed = ParsedSource::new(
        LanguageId::Java,
        wc_src.clone(),
        parse_source(LanguageId::Java, &wc_src).unwrap(),
    );
    let st_parsed = ParsedSource::new(
        LanguageId::Java,
        st_src.clone(),
        parse_source(LanguageId::Java, &st_src).unwrap(),
    );
    let wc_sel = format!("BigRec.BigRec({wc_params})");
    let st_sel = format!("BigStatic.BigStatic({st_params})");

    // Act
    let start_wc = Instant::now();
    let wc_err = extract_from_tree_cached(&wc_parsed, Some(&wc_sel), SliceKind::Signature, &wc_sel)
        .unwrap_err();
    let elapsed_wc = start_wc.elapsed();

    let start_st = Instant::now();
    let st_err = extract_from_tree_cached(&st_parsed, Some(&st_sel), SliceKind::Signature, &st_sel)
        .unwrap_err();
    let elapsed_st = start_st.elapsed();

    // Assert
    assert!(wc_err.to_string().contains("1000"), "BigRec: {wc_err}");
    assert!(st_err.to_string().contains("1000"), "BigStatic: {st_err}");
    let budget = if cfg!(debug_assertions) {
        Duration::from_secs(2)
    } else {
        Duration::from_millis(250)
    };
    assert!(elapsed_wc < budget, "BigRec took {elapsed_wc:?}");
    assert!(elapsed_st < budget, "BigStatic took {elapsed_st:?}");
}

#[test]
fn test_java_pass42_nested_imported_type_spelling_and_self_shadowing_type_param() {
    // Arrange (Pass 42 #25 & #32)
    let entry_src = concat!(
        "import java.util.Map;\n",
        "class App {\n",
        "    void handle(Map.Entry<String, String> e) {}\n",
        "    void handle(int x) {}\n",
        "}\n",
    );
    let self_tp_src = concat!(
        "package app;\n",
        "class C<C> {\n",
        "    void f(C x) {}\n",
        "    void f(int x) {}\n",
        "}\n",
        "record R<R>(R x) {\n",
        "    void g(R y) {}\n",
        "    void g(int y) {}\n",
        "}\n",
    );
    let entry_parsed = ParsedSource::new(
        LanguageId::Java,
        entry_src.to_owned(),
        parse_source(LanguageId::Java, entry_src).unwrap(),
    );
    let tp_parsed = ParsedSource::new(
        LanguageId::Java,
        self_tp_src.to_owned(),
        parse_source(LanguageId::Java, self_tp_src).unwrap(),
    );

    // Act & Assert (#25): both literal `Map.Entry` and FQN `java.util.Map.Entry` match
    for sel in [
        "App.handle(Map.Entry)",
        "App.handle(java.util.Map.Entry)",
        "App.handle(Entry)",
    ] {
        let ev =
            extract_from_tree_cached(&entry_parsed, Some(sel), SliceKind::Signature, sel).unwrap();
        assert!(ev.snapshot.as_deref().unwrap_or("").contains("Map.Entry"));
    }
    assert!(
        extract_from_tree_cached(
            &entry_parsed,
            Some("App.handle(other.Map.Entry)"),
            SliceKind::Signature,
            "wrong",
        )
        .is_err()
    );

    // Act & Assert (#32): self-shadowing `<C>` / `<R>` must NOT match `app.C` / `app.R`
    for rejected in ["C.f(app.C)", "R.R(app.R)", "R.g(app.R)"] {
        assert!(
            extract_from_tree_cached(&tp_parsed, Some(rejected), SliceKind::Signature, rejected)
                .is_err(),
            "{rejected} should not match self-shadowing type param"
        );
    }
    for ok in ["C.f(C)", "R.g(R)"] {
        assert!(extract_from_tree_cached(&tp_parsed, Some(ok), SliceKind::Signature, ok).is_ok());
    }
}

#[test]
fn test_java_pass42_overload_visit_cap_fails_closed() {
    // Arrange (Pass 42 #2): exceeding MAX_AST_NODE_VISITS_PER_EXTRACTION returns Broken cleanly
    let mut visits = crate::extractors::treesitter::cache::MAX_AST_NODE_VISITS_PER_EXTRACTION;
    let err =
        super::super::java_overload_env::charge_overload_visits(&mut visits, 1, "Big.java#Big.m")
            .unwrap_err();
    assert!(
        err.to_string().contains("AST extraction exceeds maximum"),
        "unexpected error: {err}"
    );
}

#[test]
fn test_java_pass43_enclosing_member_type_literal_qualified_selector() {
    // Arrange (Pass 43 #19): `Outer.Inner` literal member spelling matches in enclosing scope,
    // while wrong outer qualifiers and lowercase package-shadowing selectors remain rejected.
    let src = concat!(
        "package app;\n",
        "class NestedParam {\n",
        "    static class Outer { static class Inner {} }\n",
        "    void m(Outer.Inner x) {}\n",
        "    void m(int x) {}\n",
        "}\n",
    );
    let parsed = ParsedSource::new(
        LanguageId::Java,
        src.to_owned(),
        parse_source(LanguageId::Java, src).unwrap(),
    );

    // Act & Assert
    for sel in [
        "NestedParam.m(Outer.Inner)",
        "NestedParam.m(NestedParam.Outer.Inner)",
        "NestedParam.m(app.NestedParam.Outer.Inner)",
        "NestedParam.m(Inner)",
    ] {
        let ev = extract_from_tree_cached(&parsed, Some(sel), SliceKind::Signature, sel).unwrap();
        assert!(
            ev.snapshot.as_deref().unwrap_or("").contains("Outer.Inner"),
            "{sel}: {ev:?}"
        );
    }
    assert!(
        extract_from_tree_cached(
            &parsed,
            Some("NestedParam.m(app.Other.Inner)"),
            SliceKind::Signature,
            "wrong",
        )
        .is_err()
    );
}

#[test]
fn test_java_pass44_qualified_enclosing_and_dollar_under_nested_type_spellings() {
    // Arrange (Pass 44 #9): symmetric enclosing/package normalization on `c_base` and accepting
    // `$`/`_`-prefixed nested type names while keeping lowercase package-shadowing rejected.
    let src = concat!(
        "package app;\n",
        "class NestedParam {\n",
        "    static class Outer { static class Inner {} }\n",
        "    static class $Dollar { static class Inner {} }\n",
        "    void m2(app.NestedParam.Outer.Inner x) {}\n",
        "    void m2(int x) {}\n",
        "    void m3($Dollar.Inner x) {}\n",
        "    void m3(int x) {}\n",
        "    void m5(NestedParam.Outer.Inner x) {}\n",
        "    void m5(int x) {}\n",
        "}\n",
        "class Top {\n",
        "    static class Outer { static class Inner {} }\n",
        "    static class Ov {\n",
        "        static class _Under { static class Inner {} }\n",
        "        void m(Top.Outer.Inner x) {}\n",
        "        void m(int x) {}\n",
        "        void m1(_Under.Inner x) {}\n",
        "        void m1(int x) {}\n",
        "    }\n",
        "}\n",
    );
    let parsed = ParsedSource::new(
        LanguageId::Java,
        src.to_owned(),
        parse_source(LanguageId::Java, src).unwrap(),
    );

    // Act & Assert
    for (sel, expected_frag) in [
        (
            "NestedParam.m2(Outer.Inner)",
            "m2(app.NestedParam.Outer.Inner x)",
        ),
        (
            "NestedParam.m2(NestedParam.Outer.Inner)",
            "m2(app.NestedParam.Outer.Inner x)",
        ),
        (
            "NestedParam.m2(app.NestedParam.Outer.Inner)",
            "m2(app.NestedParam.Outer.Inner x)",
        ),
        (
            "NestedParam.m5(Outer.Inner)",
            "m5(NestedParam.Outer.Inner x)",
        ),
        ("Top.Ov.m(Outer.Inner)", "m(Top.Outer.Inner x)"),
        ("NestedParam.m3($Dollar.Inner)", "m3($Dollar.Inner x)"),
        ("Top.Ov.m1(_Under.Inner)", "m1(_Under.Inner x)"),
    ] {
        let ev = extract_from_tree_cached(&parsed, Some(sel), SliceKind::Signature, sel).unwrap();
        assert!(
            ev.snapshot.as_deref().unwrap_or("").contains(expected_frag),
            "{sel}: {ev:?}"
        );
    }
    for rejected in [
        "NestedParam.m2(app.Other.Inner)",
        "NestedParam.m5(app.Other.Inner)",
        "Top.Ov.m(app.Other.Inner)",
        "NestedParam.m3(app.Other.Inner)",
        "Top.Ov.m1(app.Other.Inner)",
    ] {
        assert!(
            extract_from_tree_cached(&parsed, Some(rejected), SliceKind::Signature, rejected)
                .is_err(),
            "{rejected} should not match"
        );
    }
}

fn parse_java(src: &str) -> ParsedSource {
    ParsedSource::new(
        LanguageId::Java,
        src.to_owned(),
        parse_source(LanguageId::Java, src).unwrap(),
    )
}

#[test]
fn test_java_pass45_matches_rel_via_scope_respects_single_type_and_static_imports() {
    // Arrange (Pass 45 #18): single-type and single-static imports shadow same-package fallback
    // in `matches_rel_via_scope`, while same-unit top-level types still shadow static imports.
    let both = parse_java(concat!(
        "package p;\n",
        "import java.util.Map;\n",
        "class Outer {\n",
        "    void m(p.Map.Entry x) {}\n",
        "    void m(Map.Entry x) {}\n",
        "}\n",
    ));
    let only_pkg = parse_java(
        "package p;\nimport java.util.Map;\nclass Outer {\n    void m(p.Map.Entry x) {}\n}\n",
    );
    let static_shadow = parse_java(
        "package p;\nimport static q.Holder.Map;\nclass Outer {\n    void m(p.Map.Entry x) {}\n}\n",
    );
    let top_level_wins = parse_java(concat!(
        "package p;\nimport static q.Holder.Map;\nclass Map { static class Entry {} }\n",
        "class Outer {\n    void m(p.Map.Entry x) {}\n}\n",
    ));
    let sel = "Outer.m(Map.Entry)";

    // Act & Assert
    let ev = extract_from_tree_cached(&both, Some(sel), SliceKind::Signature, sel).unwrap();
    assert!(
        ev.snapshot
            .as_deref()
            .unwrap_or("")
            .contains("m(Map.Entry x)")
    );
    assert!(extract_from_tree_cached(&only_pkg, Some(sel), SliceKind::Signature, sel).is_err());
    assert!(
        extract_from_tree_cached(&static_shadow, Some(sel), SliceKind::Signature, sel).is_err()
    );
    let top_ev =
        extract_from_tree_cached(&top_level_wins, Some(sel), SliceKind::Signature, sel).unwrap();
    assert!(
        top_ev
            .snapshot
            .as_deref()
            .unwrap_or("")
            .contains("m(p.Map.Entry x)")
    );
}

#[test]
fn test_java_pass45_symmetric_nested_type_overload_selectors() {
    // Arrange (Pass 45 #39): `Mid.Inner` vs simple `Inner`, `Map.Entry` vs `java.util.Map.Entry`,
    // static-imported `Map.Entry` vs FQN, and `Thread.State` vs `java.lang.Thread.State`.
    let nested = parse_java(concat!(
        "package app;\nclass Outer { static class Mid { static class Inner {}\n",
        "    void m(Inner x) {}\n    void m(int x) {}\n} }\n",
    ));
    let map = parse_java(concat!(
        "package app;\nimport java.util.Map;\nclass C {\n",
        "    void m(java.util.Map.Entry x) {}\n    void m(int x) {}\n}\n",
    ));
    let static_map = parse_java(concat!(
        "package app;\nimport static pkg.Holder.Map;\nclass C {\n",
        "    void m(pkg.Holder.Map.Entry x) {}\n    void m(int x) {}\n}\n",
    ));
    let thread = parse_java(
        "package app;\nclass C {\n    void m(java.lang.Thread.State x) {}\n    void m(int x) {}\n}\n",
    );
    let accepted = [
        (&nested, "Outer.Mid.m(Mid.Inner)", "m(Inner x)"),
        (&nested, "Outer.Mid.m(Outer.Mid.Inner)", "m(Inner x)"),
        (&map, "C.m(Map.Entry)", "m(java.util.Map.Entry x)"),
        (&static_map, "C.m(Map.Entry)", "m(pkg.Holder.Map.Entry x)"),
        (&thread, "C.m(Thread.State)", "m(java.lang.Thread.State x)"),
    ];
    let shadowed = [
        (&nested, "Outer.Mid.m(Other.Inner)"),
        (
            &parse_java(
                "package app;\nimport other.Map;\nclass C { void m(java.util.Map.Entry x) {} void m(int x) {} }\n",
            ),
            "C.m(Map.Entry)",
        ),
        (
            &parse_java(
                "package app;\nclass C { static class Thread { static class State {} } void m(java.lang.Thread.State x) {} void m(int x) {} }\n",
            ),
            "C.m(Thread.State)",
        ),
        (
            &parse_java(
                "package app;\nimport other.Thread;\nclass C { void m(java.lang.Thread.State x) {} void m(int x) {} }\n",
            ),
            "C.m(Thread.State)",
        ),
    ];

    // Act & Assert
    for (parsed, sel, expected) in accepted {
        let ev = extract_from_tree_cached(parsed, Some(sel), SliceKind::Signature, sel).unwrap();
        assert!(
            ev.snapshot.as_deref().unwrap_or("").contains(expected),
            "{sel}: {ev:?}"
        );
    }
    for (parsed, rejected) in shadowed {
        assert!(
            extract_from_tree_cached(parsed, Some(rejected), SliceKind::Signature, rejected)
                .is_err(),
            "{rejected} should not match"
        );
    }
}

#[test]
fn test_java_pass46_symmetric_wildcard_overload_selectors() {
    // Arrange (Pass 46 #5): wildcard type and static imports must match symmetrically whether
    // the candidate parameter or selector is fully qualified.
    let wc_type = parse_java(concat!(
        "package app;\n",
        "import java.util.*;\n",
        "class C {\n",
        "    void wcTypeFqn(java.util.Map.Entry<?, ?> e) {}\n",
        "    void wcTypeFqn(int x) {}\n",
        "    void wcTypeShort(Map.Entry<?, ?> e) {}\n",
        "    void wcTypeShort(int x) {}\n",
        "}\n",
    ));
    let wc_static = parse_java(concat!(
        "package app;\n",
        "import static pkg.Holder.*;\n",
        "class C {\n",
        "    void wcStaticFqn(pkg.Holder.Nested.Leaf x) {}\n",
        "    void wcStaticFqn(int x) {}\n",
        "    void wcStaticShort(Nested.Leaf x) {}\n",
        "    void wcStaticShort(int x) {}\n",
        "}\n",
    ));
    let accepted = [
        (
            &wc_type,
            "C.wcTypeFqn(Map.Entry)",
            "wcTypeFqn(java.util.Map.Entry",
        ),
        (
            &wc_type,
            "C.wcTypeShort(java.util.Map.Entry)",
            "wcTypeShort(Map.Entry",
        ),
        (
            &wc_static,
            "C.wcStaticFqn(Nested.Leaf)",
            "wcStaticFqn(pkg.Holder.Nested.Leaf",
        ),
        (
            &wc_static,
            "C.wcStaticShort(pkg.Holder.Nested.Leaf)",
            "wcStaticShort(Nested.Leaf",
        ),
    ];

    // Act & Assert
    for (parsed, sel, expected) in accepted {
        let ev = extract_from_tree_cached(parsed, Some(sel), SliceKind::Signature, sel).unwrap();
        assert!(
            ev.snapshot.as_deref().unwrap_or("").contains(expected),
            "{sel}: {ev:?}"
        );
    }
}

#[test]
fn test_java_pass46_wildcard_overload_selectors_respect_shadowing() {
    // Arrange (Pass 46 #5 negative controls): shadowing by single-type import, top-level type,
    // single-static import, enclosing member type, or type param must block wildcard matching.
    let shadowed = [
        "package app;\nimport java.util.*;\nimport other.Map;\nclass C { void f(java.util.Map.Entry<?, ?> e) {} void f(int x) {} }\n",
        "package app;\nimport java.util.*;\nclass Map { static class Entry {} }\nclass C { void f(java.util.Map.Entry<?, ?> e) {} void f(int x) {} }\n",
        "package app;\nimport java.util.*;\nimport static other.H.Map;\nclass C { void f(java.util.Map.Entry<?, ?> e) {} void f(int x) {} }\n",
        "package app;\nimport java.util.*;\nclass C { static class Map { static class Entry {} } void f(java.util.Map.Entry<?, ?> e) {} void f(int x) {} }\n",
        "package app;\nimport java.util.*;\nclass C<Map> { void f(java.util.Map.Entry<?, ?> e) {} void f(int x) {} }\n",
    ];

    // Act & Assert
    for src in shadowed {
        let parsed = parse_java(src);
        assert!(
            extract_from_tree_cached(
                &parsed,
                Some("C.f(Map.Entry)"),
                SliceKind::Signature,
                "C.f(Map.Entry)",
            )
            .is_err(),
            "C.f(Map.Entry) should be shadowed in:\n{src}"
        );
    }
}

#[test]
fn test_java_pass46_simple_imported_params_accept_partial_selectors() {
    // Arrange (Pass 46 #15): simple single-type and single-static imported parameter types must
    // match partially-qualified selectors via the canonical FQN (including >32 static imports).
    let single_wc = parse_java(concat!(
        "package app;\n",
        "import java.util.*;\n",
        "import java.util.Map.Entry;\n",
        "class C {\n",
        "    void singleTypeShort(Entry<?, ?> e) {}\n",
        "    void singleTypeShort(int x) {}\n",
        "}\n",
    ));
    let single_pair = parse_java(concat!(
        "package app;\n",
        "import java.util.Map;\n",
        "import java.util.Map.Entry;\n",
        "class C {\n",
        "    void f(Entry<?, ?> e) {}\n",
        "    void f(int x) {}\n",
        "}\n",
    ));
    let static_pair = parse_java(concat!(
        "package app;\n",
        "import pkg.Holder;\n",
        "import static pkg.Holder.Nested;\n",
        "class C {\n",
        "    void staticSimple(Nested x) {}\n",
        "    void staticSimple(int x) {}\n",
        "}\n",
    ));
    let static_wc = parse_java(concat!(
        "package app;\n",
        "import pkg.*;\n",
        "import static pkg.Holder.Nested;\n",
        "class C {\n",
        "    void f(Nested x) {}\n",
        "    void f(int x) {}\n",
        "}\n",
    ));
    let mut high_card_src =
        String::from("package app;\nimport pkg.Holder;\nimport static pkg.Holder.Nested;\n");
    for i in 0..40 {
        writeln!(high_card_src, "import static p{i}.Holder.Nested;").unwrap();
    }
    high_card_src.push_str("class C { void f(Nested x) {} void f(int x) {} }\n");
    let high_card = parse_java(&high_card_src);

    let accepted = [
        (
            &single_wc,
            "C.singleTypeShort(Map.Entry)",
            "singleTypeShort(Entry",
        ),
        (&single_pair, "C.f(Map.Entry)", "f(Entry"),
        (
            &static_pair,
            "C.staticSimple(Holder.Nested)",
            "staticSimple(Nested",
        ),
        (&static_wc, "C.f(Holder.Nested)", "f(Nested"),
        (&high_card, "C.f(Holder.Nested)", "f(Nested"),
    ];

    // Act & Assert
    for (parsed, sel, expected) in accepted {
        let ev = extract_from_tree_cached(parsed, Some(sel), SliceKind::Signature, sel).unwrap();
        assert!(
            ev.snapshot.as_deref().unwrap_or("").contains(expected),
            "{sel}: {ev:?}"
        );
    }
}

#[test]
fn test_java_pass46_simple_imported_params_respect_shadowing() {
    // Arrange (Pass 46 #15 negative controls): shadowed heads and bogus prefixes must stay rejected.
    let shadowed = [
        (
            "package app;\nimport other.Map;\nimport java.util.Map.Entry;\nclass C { void f(Entry<?, ?> e) {} void f(int x) {} }\n",
            "C.f(Map.Entry)",
        ),
        (
            "package app;\nimport other.Holder;\nimport static pkg.Holder.Nested;\nclass C { void f(Nested x) {} void f(int x) {} }\n",
            "C.f(Holder.Nested)",
        ),
        (
            "package app;\nimport w.*;\nimport java.util.Map.Entry;\nclass C { void f(Entry<?, ?> e) {} void f(int x) {} }\n",
            "C.f(w.java.util.Map.Entry)",
        ),
        (
            "package p;\nimport java.util.Map.Entry;\nclass C { void f(Entry<?, ?> e) {} void f(int x) {} }\n",
            "C.f(p.java.util.Map.Entry)",
        ),
    ];

    // Act & Assert
    for (src, rejected) in shadowed {
        let parsed = parse_java(src);
        assert!(
            extract_from_tree_cached(&parsed, Some(rejected), SliceKind::Signature, rejected)
                .is_err(),
            "{rejected} should not match in:\n{src}"
        );
    }
}

fn extra_static_imports(n: usize, suffix: &str) -> String {
    let mut extra = String::new();
    for i in 1..n {
        writeln!(extra, "import static p{i}.{suffix};").unwrap();
    }
    extra
}

fn assert_java_sig_contains(src: &str, selector: &str, expected: &str) {
    let ev = extract_from_tree_cached(
        &parse_java(src),
        Some(selector),
        SliceKind::Signature,
        selector,
    )
    .unwrap();
    assert!(
        ev.snapshot.as_deref().unwrap_or("").contains(expected),
        "{selector}: {ev:?}"
    );
}

#[test]
fn test_java_pass47_static_import_hash_threshold_parity_at_32_and_33_positive() {
    // Arrange (#10): N=32 and N=33 static imports for `Inner` must resolve identically across
    // wildcard imports, enclosing sibling types, and static-imported heads.
    for n in [32usize, 33usize] {
        let extra = extra_static_imports(n, "Holder.Inner");
        let wc_src = format!(
            "package app;\nimport com.target.*;\nimport static com.target.Owner.Inner;\n{extra}class Demo {{\n    void m(Inner x) {{}}\n    void m(other.Inner x) {{}}\n}}\n"
        );
        let enc_src = format!(
            "package app;\nimport static app.Outer.Mid.Inner;\n{extra}class Outer {{\n    static class Mid {{ static class Inner {{}} }}\n    static class Demo {{\n        void m(Inner x) {{}}\n        void m(other.Inner x) {{}}\n    }}\n}}\n"
        );
        let static_head_src = format!(
            "package app;\nimport static com.target.Holder;\nimport static com.target.Holder.Inner;\n{extra}class Demo {{\n    void m(Inner x) {{}}\n    void m(other.Inner x) {{}}\n}}\n"
        );

        assert_java_sig_contains(&wc_src, "Demo.m(Owner.Inner)", "m(Inner x)");
        assert_java_sig_contains(&enc_src, "Outer.Demo.m(Mid.Inner)", "m(Inner x)");
        assert_java_sig_contains(&static_head_src, "Demo.m(Holder.Inner)", "m(Inner x)");
    }
}

#[test]
fn test_java_pass47_static_import_hash_threshold_parity_at_32_and_33_shadowed() {
    // Arrange (#10): shadowed heads must fail identically at N=32 and N=33
    for n in [32usize, 33usize] {
        let extra = extra_static_imports(n, "Holder.Inner");
        let shadowed = [
            format!(
                "package app;\nimport com.target.*;\nimport com.other.Owner;\nimport static com.target.Owner.Inner;\n{extra}class Demo {{ void m(Inner x) {{}} void m(other.Inner x) {{}} }}\n"
            ),
            format!(
                "package app;\nimport com.target.*;\nimport static com.target.Owner.Inner;\n{extra}class Owner {{}}\nclass Demo {{ void m(Inner x) {{}} void m(other.Inner x) {{}} }}\n"
            ),
            format!(
                "package app;\nimport com.target.*;\nimport static com.other.H.Owner;\nimport static com.target.Owner.Inner;\n{extra}class Demo {{ void m(Inner x) {{}} void m(other.Inner x) {{}} }}\n"
            ),
            format!(
                "package app;\nimport com.target.*;\nimport static com.target.Owner.Inner;\n{extra}class Demo {{ static class Owner {{}} void m(Inner x) {{}} void m(other.Inner x) {{}} }}\n"
            ),
            format!(
                "package app;\nimport com.target.*;\nimport static com.target.Owner.Inner;\n{extra}class Demo<Owner> {{ void m(Inner x) {{}} void m(other.Inner x) {{}} }}\n"
            ),
        ];
        for src in shadowed {
            assert!(
                extract_from_tree_cached(
                    &parse_java(&src),
                    Some("Demo.m(Owner.Inner)"),
                    SliceKind::Signature,
                    "shadow",
                )
                .is_err(),
                "N={n} Demo.m(Owner.Inner) should be shadowed in:\n{src}"
            );
        }
    }
}

#[test]
fn test_java_pass47_partial_qualified_static_imported_selectors() {
    // Arrange (#22): `Owner.Holder.Nested` resolves `Holder` via single-type, wildcard, or
    // same-package `Owner` symmetrically for both `m(Holder.Nested)` and `m(Owner.Holder.Nested)`.
    let p22_single = concat!(
        "package app;\nimport com.lib.Owner;\nimport static com.lib.Owner.Holder;\n",
        "class Demo { void m(Holder.Nested x) {} void m(com.other.Holder.Nested x) {} }\n",
    );
    let p22_wildcard = concat!(
        "package app;\nimport com.lib.*;\nimport static com.lib.Owner.Holder;\n",
        "class Demo { void m(Holder.Nested x) {} void m(com.other.Holder.Nested x) {} }\n",
    );
    let p22_reverse = concat!(
        "package app;\nimport com.lib.Owner;\nimport static com.lib.Owner.Holder;\n",
        "class Demo { void m(Owner.Holder.Nested x) {} void m(com.other.Holder.Nested x) {} }\n",
    );
    let p22_reverse_wc = concat!(
        "package app;\nimport com.lib.*;\nimport static com.lib.Owner.Holder;\n",
        "class Demo { void m(Owner.Holder.Nested x) {} void m(com.other.Holder.Nested x) {} }\n",
    );
    let p22_many = format!(
        "package app;\nimport com.lib.*;\nimport static com.lib.Owner.Holder;\n{}class Demo {{ void m(Holder.Nested x) {{}} void m(com.other.Holder.Nested x) {{}} }}\n",
        extra_static_imports(36, "Sub.Holder")
    );

    for (src, sel, expected) in [
        (p22_single, "Demo.m(Owner.Holder.Nested)", "m(Holder.Nested"),
        (
            p22_wildcard,
            "Demo.m(Owner.Holder.Nested)",
            "m(Holder.Nested",
        ),
        (
            p22_many.as_str(),
            "Demo.m(Owner.Holder.Nested)",
            "m(Holder.Nested",
        ),
        (
            p22_reverse,
            "Demo.m(Holder.Nested)",
            "m(Owner.Holder.Nested",
        ),
        (
            p22_reverse_wc,
            "Demo.m(Holder.Nested)",
            "m(Owner.Holder.Nested",
        ),
    ] {
        assert_java_sig_contains(src, sel, expected);
    }

    for (src, sel) in [
        (
            "package app;\nimport com.lib.*;\nimport com.other.Owner;\nimport static com.lib.Owner.Holder;\nclass Demo { void m(Holder.Nested x) {} void m(com.other.Holder.Nested x) {} }\n",
            "Demo.m(Owner.Holder.Nested)",
        ),
        (
            "package app;\nimport com.lib.*;\nimport static com.lib.Owner.Holder;\nclass Demo<Owner> { void m(Holder.Nested x) {} void m(com.other.Holder.Nested x) {} }\n",
            "Demo.m(Owner.Holder.Nested)",
        ),
        (
            "package app;\nimport com.lib.*;\nimport static com.lib.Owner.Holder;\nclass Demo { void m(Holder.Nested x) {} void m(com.other.Holder.Nested x) {} }\n",
            "Demo.m(Other.Holder.Nested)",
        ),
    ] {
        assert!(
            extract_from_tree_cached(&parse_java(src), Some(sel), SliceKind::Signature, sel)
                .is_err(),
            "{sel} should be rejected in:\n{src}"
        );
    }
}

#[test]
fn test_java_pass47_partial_qualified_type_imported_selectors_positive() {
    // Arrange (#23): `Sub.Owner.Inner` resolves `Owner` via single-type import + wildcard/type/pkg
    let p23_wildcard = concat!(
        "package app;\nimport com.lib.*;\nimport com.lib.Sub.Owner;\n",
        "class Demo { void m(Owner.Inner x) {} void m(com.other.Sub.Owner.Inner x) {} }\n",
    );
    let p23_single = concat!(
        "package app;\nimport com.lib.Sub;\nimport com.lib.Sub.Owner;\n",
        "class Demo { void m(Owner.Inner x) {} void m(com.other.Sub.Owner.Inner x) {} }\n",
    );
    let p23_reverse = concat!(
        "package app;\nimport com.lib.*;\nimport com.lib.Sub.Owner;\n",
        "class Demo { void m(Sub.Owner.Inner x) {} void m(com.other.Sub.Owner.Inner x) {} }\n",
    );
    let p23_shadow_prefers_other = concat!(
        "package app;\nimport com.lib.*;\nimport com.lib.Sub.Owner;\nimport com.other.Sub;\n",
        "class Demo { void m(Owner.Inner x) {} void m(com.other.Sub.Owner.Inner x) {} }\n",
    );

    for (src, sel, expected) in [
        (p23_wildcard, "Demo.m(Sub.Owner.Inner)", "m(Owner.Inner"),
        (p23_single, "Demo.m(Sub.Owner.Inner)", "m(Owner.Inner"),
        (p23_reverse, "Demo.m(Owner.Inner)", "m(Sub.Owner.Inner"),
        (
            p23_shadow_prefers_other,
            "Demo.m(Sub.Owner.Inner)",
            "m(com.other.Sub.Owner.Inner",
        ),
    ] {
        assert_java_sig_contains(src, sel, expected);
    }
}

#[test]
fn test_java_pass47_partial_qualified_type_imported_selectors_shadowed() {
    // Arrange & Assert (#23): shadowed and mismatched cases must fail cleanly
    for (src, sel) in [
        (
            "package app;\nimport com.lib.*;\nimport com.lib.Sub.Owner;\nimport com.other.Sub;\nclass Demo { void m(Owner.Inner x) {} void m(int x) {} }\n",
            "Demo.m(Sub.Owner.Inner)",
        ),
        (
            "package app;\nimport com.lib.*;\nimport com.lib.Sub.Owner;\nimport com.other.Sub;\nclass Demo { void m(Sub.Owner.Inner x) {} void m(int x) {} }\n",
            "Demo.m(Owner.Inner)",
        ),
        (
            "package app;\nimport com.lib.*;\nimport com.lib.Sub.Owner;\nclass Sub {}\nclass Demo { void m(Owner.Inner x) {} void m(com.other.Sub.Owner.Inner x) {} }\n",
            "Demo.m(Sub.Owner.Inner)",
        ),
        (
            "package app;\nimport com.lib.*;\nimport com.lib.Sub.Owner;\nclass Demo<Sub> { void m(Owner.Inner x) {} void m(com.other.Sub.Owner.Inner x) {} }\n",
            "Demo.m(Sub.Owner.Inner)",
        ),
        (
            "package app;\nimport com.lib.*;\nimport com.lib.Sub.Owner;\nclass Demo { void m(Owner.Inner x) {} void m(com.other.Sub.Owner.Inner x) {} }\n",
            "Demo.m(Other.Sub.Owner.Inner)",
        ),
    ] {
        assert!(
            extract_from_tree_cached(&parse_java(src), Some(sel), SliceKind::Signature, sel)
                .is_err(),
            "{sel} should be rejected in:\n{src}"
        );
    }
}

#[test]
fn test_java_pass48_m22_shorter_imported_partial_qualified_selectors() {
    // Arrange (#22): same-file top-level, enclosing nested, and static-imported candidates must
    // match shorter imported partial-qualified selectors (`Mid.Inner`) symmetrically.
    let same_file_type = concat!(
        "package p;\n",
        "import p.OverloadSameFile.Mid;\n",
        "public class OverloadSameFile { public static class Mid { public static class Inner {} } }\n",
        "class Sibling { void f(OverloadSameFile.Mid.Inner x) {} void f(String x) {} }\n",
    );
    let same_file_static = concat!(
        "package p;\n",
        "import static p.OverloadSameFile.Mid;\n",
        "public class OverloadSameFile { public static class Mid { public static class Inner {} } }\n",
        "class Sibling { void f(OverloadSameFile.Mid.Inner x) {} void f(String x) {} }\n",
    );
    let same_file_wc = concat!(
        "package p;\n",
        "import p.OverloadSameFile.*;\n",
        "public class OverloadSameFile { public static class Mid { public static class Inner {} } }\n",
        "class Sibling { void f(OverloadSameFile.Mid.Inner x) {} void f(String x) {} }\n",
    );
    let same_file_default_pkg = concat!(
        "import OverloadSameFile.Mid;\n",
        "public class OverloadSameFile { public static class Mid { public static class Inner {} } }\n",
        "class Sibling { void f(OverloadSameFile.Mid.Inner x) {} void f(String x) {} }\n",
    );
    let enclosing_type = concat!(
        "package p;\n",
        "import p.Outer.Sub.Mid;\n",
        "class Outer {\n",
        "    static class Sub { static class Mid { static class Inner {} } }\n",
        "    void f(Sub.Mid.Inner x) {}\n",
        "    void f(String x) {}\n",
        "}\n",
    );
    let enclosing_wc = concat!(
        "package p;\n",
        "import p.Outer.Sub.*;\n",
        "class Outer {\n",
        "    static class Sub { static class Mid { static class Inner {} } }\n",
        "    void f(Sub.Mid.Inner x) {}\n",
        "    void f(String x) {}\n",
        "}\n",
    );
    let enclosing_default_pkg = concat!(
        "import Outer.Sub.Mid;\n",
        "class Outer {\n",
        "    static class Sub { static class Mid { static class Inner {} } }\n",
        "    void f(Sub.Mid.Inner x) {}\n",
        "    void f(String x) {}\n",
        "}\n",
    );

    for (src, sel, expected) in [
        (
            same_file_type,
            "Sibling.f(Mid.Inner)",
            "f(OverloadSameFile.Mid.Inner",
        ),
        (
            same_file_static,
            "Sibling.f(Mid.Inner)",
            "f(OverloadSameFile.Mid.Inner",
        ),
        (
            same_file_wc,
            "Sibling.f(Mid.Inner)",
            "f(OverloadSameFile.Mid.Inner",
        ),
        (
            same_file_default_pkg,
            "Sibling.f(Mid.Inner)",
            "f(OverloadSameFile.Mid.Inner",
        ),
        (enclosing_type, "Outer.f(Mid.Inner)", "f(Sub.Mid.Inner"),
        (enclosing_wc, "Outer.f(Mid.Inner)", "f(Sub.Mid.Inner"),
        (
            enclosing_default_pkg,
            "Outer.f(Mid.Inner)",
            "f(Sub.Mid.Inner",
        ),
    ] {
        assert_java_sig_contains(src, sel, expected);
    }
}

#[test]
fn test_java_pass48_m22_shorter_imported_static_selectors() {
    // Static-imported `Outer.Mid.Inner` -> `(Mid.Inner)` at both N=1 and N=33 static imports
    for n in [1usize, 33usize] {
        let extra = extra_static_imports(n, "Holder.Outer");
        let st_type = format!(
            "package p;\nimport pkg.Holder.Outer.Mid;\nimport static pkg.Holder.Outer;\n{extra}class Demo {{ void f(Outer.Mid.Inner x) {{}} void f(String x) {{}} }}\n"
        );
        let st_static = format!(
            "package p;\nimport static pkg.Holder.Outer;\nimport static pkg.Holder.Outer.Mid;\n{extra}class Demo {{ void f(Outer.Mid.Inner x) {{}} void f(String x) {{}} }}\n"
        );
        let st_wc = format!(
            "package p;\nimport pkg.Holder.Outer.*;\nimport static pkg.Holder.Outer;\n{extra}class Demo {{ void f(Outer.Mid.Inner x) {{}} void f(String x) {{}} }}\n"
        );
        let st_mid = format!(
            "package p;\nimport pkg.Holder.Outer.Sub.*;\nimport static pkg.Holder.Outer;\n{extra}class Demo {{ void f(Outer.Sub.Mid.Inner x) {{}} void f(String x) {{}} }}\n"
        );
        for src in [st_type, st_static, st_wc, st_mid] {
            assert_java_sig_contains(&src, "Demo.f(Mid.Inner)", "Mid.Inner x)");
        }
    }
}

#[test]
fn test_java_pass48_m22_shorter_partial_selectors_respect_shadowing() {
    // Arrange & Assert (#22 negative controls): shadowed `Mid` across same-file, enclosing, and
    // static-imported candidates (at N=1 and N=33) must NOT falsely match `(Mid.Inner)`.
    let shadowed_cases = [
        (
            "package p;\nimport other.Mid;\npublic class OverloadSameFile { public static class Mid { public static class Inner {} } }\nclass Sibling { void f(OverloadSameFile.Mid.Inner x) {} void f(String x) {} }\n",
            "Sibling.f(Mid.Inner)",
        ),
        (
            "package p;\nimport p.OverloadSameFile.*;\npublic class OverloadSameFile { public static class Mid { public static class Inner {} } }\nclass Mid {}\nclass Sibling { void f(OverloadSameFile.Mid.Inner x) {} void f(String x) {} }\n",
            "Sibling.f(Mid.Inner)",
        ),
        (
            "package p;\nimport p.OverloadSameFile.Mid;\npublic class OverloadSameFile { public static class Mid { public static class Inner {} } }\nclass Sibling { static class Mid {} void f(OverloadSameFile.Mid.Inner x) {} void f(String x) {} }\n",
            "Sibling.f(Mid.Inner)",
        ),
        (
            "package p;\nimport p.OverloadSameFile.Mid;\npublic class OverloadSameFile { public static class Mid { public static class Inner {} } }\nclass Sibling<Mid> { void f(OverloadSameFile.Mid.Inner x) {} void f(String x) {} }\n",
            "Sibling.f(Mid.Inner)",
        ),
        (
            "package p;\nimport other.Mid;\nclass Outer { static class Sub { static class Mid { static class Inner {} } } void f(Sub.Mid.Inner x) {} void f(String x) {} }\n",
            "Outer.f(Mid.Inner)",
        ),
        (
            "package p;\nimport p.Outer.Sub.Mid;\nclass Outer { static class Mid {} static class Sub { static class Mid { static class Inner {} } } void f(Sub.Mid.Inner x) {} void f(String x) {} }\n",
            "Outer.f(Mid.Inner)",
        ),
        (
            "package p;\nimport p.Outer.Sub.Mid;\nclass Outer<Mid> { static class Sub { static class Mid { static class Inner {} } } void f(Sub.Mid.Inner x) {} void f(String x) {} }\n",
            "Outer.f(Mid.Inner)",
        ),
        (
            "package p;\nclass Outer { static class Sub { static class Mid { static class Inner {} } } void f(Sub.Mid.Inner x) {} void f(String x) {} }\n",
            "Outer.f(Mid.Inner)",
        ),
    ];

    for (src, sel) in shadowed_cases {
        assert!(
            extract_from_tree_cached(&parse_java(src), Some(sel), SliceKind::Signature, sel)
                .is_err(),
            "{sel} should be rejected in:\n{src}"
        );
    }

    for n in [1usize, 33usize] {
        let extra = extra_static_imports(n, "Holder.Outer");
        let st_shadowed = [
            format!(
                "package p;\nimport other.Mid;\nimport static pkg.Holder.Outer;\n{extra}class Demo {{ void f(Outer.Mid.Inner x) {{}} void f(String x) {{}} }}\n"
            ),
            format!(
                "package p;\nimport pkg.Holder.Outer.*;\nimport static pkg.Holder.Outer;\n{extra}class Mid {{}}\nclass Demo {{ void f(Outer.Mid.Inner x) {{}} void f(String x) {{}} }}\n"
            ),
            format!(
                "package p;\nimport pkg.Holder.Outer.Mid;\nimport static pkg.Holder.Outer;\n{extra}class Demo {{ static class Mid {{}} void f(Outer.Mid.Inner x) {{}} void f(String x) {{}} }}\n"
            ),
            format!(
                "package p;\nimport pkg.Holder.Outer.Mid;\nimport static pkg.Holder.Outer;\n{extra}class Demo<Mid> {{ void f(Outer.Mid.Inner x) {{}} void f(String x) {{}} }}\n"
            ),
            format!(
                "package p;\nimport static other.H.Mid;\nimport static pkg.Holder.Outer;\n{extra}class Demo {{ void f(Outer.Mid.Inner x) {{}} void f(String x) {{}} }}\n"
            ),
        ];
        for src in st_shadowed {
            assert!(
                extract_from_tree_cached(
                    &parse_java(&src),
                    Some("Demo.f(Mid.Inner)"),
                    SliceKind::Signature,
                    "Demo.f(Mid.Inner)",
                )
                .is_err(),
                "N={n} Demo.f(Mid.Inner) should be rejected in:\n{src}"
            );
        }
    }
}
