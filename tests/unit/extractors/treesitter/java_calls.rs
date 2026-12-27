use std::fmt::Write as _;
use std::time::{Duration, Instant};

use crate::extractors::languages::{LanguageId, parse_source};
use crate::extractors::treesitter::{ParsedSource, extract_from_tree_cached};
use crate::models::SliceKind;

fn deps_of(src: &str, sel: &str) -> String {
    let parsed = ParsedSource::new(
        LanguageId::Java,
        src.to_owned(),
        parse_source(LanguageId::Java, src).unwrap(),
    );
    extract_from_tree_cached(&parsed, Some(sel), SliceKind::Deps, sel)
        .unwrap()
        .canonical
}

#[test]
fn test_java_duplicate_static_import_fanout_deduplicated_and_linear() {
    // Arrange (Pass 39 #4): 4,000 duplicate `import static` declarations sharing simple name `f`
    // and 1,000 calls/refs to `f` must expand once per walk, not O(Imports * Calls).
    let mut src = String::new();
    for i in 0..4_000 {
        writeln!(src, "import static pkg{i}.Util.f;").unwrap();
    }
    src.push_str("class Fanout {\n    void run() {\n");
    for _ in 0..1_000 {
        src.push_str("        f();\n");
        src.push_str("        Object x = f;\n");
    }
    src.push_str("    }\n}\n");

    let parsed = ParsedSource::new(
        LanguageId::Java,
        src.clone(),
        parse_source(LanguageId::Java, &src).unwrap(),
    );

    // Act
    let start = Instant::now();
    let deps = extract_from_tree_cached(&parsed, Some("Fanout.run"), SliceKind::Deps, "Fanout.run")
        .unwrap()
        .canonical;
    let elapsed = start.elapsed();

    // Assert
    let lines: Vec<&str> = deps.lines().collect();
    assert_eq!(lines.len(), 8_000);
    assert!(lines.contains(&"call:pkg0.Util.f"));
    assert!(lines.contains(&"import:static pkg3999.Util.f"));
    assert!(
        elapsed < Duration::from_secs(2),
        "duplicate static-import fanout took too long: {elapsed:?}"
    );
}

#[test]
fn test_java_multi_static_imports_emit_all_candidates_order_invariantly() {
    // Arrange (Pass 39 #31): flipping import declaration order must produce identical deps.
    let body = concat!(
        "class C {\n",
        "    void callMethod() { Helper.run(); }\n",
        "    Runnable mref() { return Helper::run; }\n",
        "    Object ctor() { return new Helper(); }\n",
        "    Object ctorRef() { return (java.util.function.Supplier<Object>) Helper::new; }\n",
        "}\n",
    );
    let src_ab =
        format!("import static pkg.a.Outer.Helper;\nimport static pkg.b.Outer.Helper;\n{body}");
    let src_ba =
        format!("import static pkg.b.Outer.Helper;\nimport static pkg.a.Outer.Helper;\n{body}");

    // Act & Assert
    for (sel, expected_a, expected_b) in [
        (
            "C.callMethod",
            "call:pkg.a.Outer.Helper.run",
            "call:pkg.b.Outer.Helper.run",
        ),
        (
            "C.mref",
            "call:pkg.a.Outer.Helper.run",
            "call:pkg.b.Outer.Helper.run",
        ),
        (
            "C.ctor",
            "call:pkg.a.Outer.Helper",
            "call:pkg.b.Outer.Helper",
        ),
        (
            "C.ctorRef",
            "call:pkg.a.Outer.Helper",
            "call:pkg.b.Outer.Helper",
        ),
    ] {
        let da = deps_of(&src_ab, sel);
        let db = deps_of(&src_ba, sel);
        assert_eq!(da, db, "{sel} depended on import declaration order");
        assert!(
            da.contains(expected_a),
            "{sel} missing {expected_a}: {da:?}"
        );
        assert!(
            da.contains(expected_b),
            "{sel} missing {expected_b}: {da:?}"
        );
    }
}

#[test]
fn test_java_qualified_new_and_qualified_ctor_refs_and_type_only_shadows() {
    let src = concat!(
        "import com.other.Inner;\nimport com.other.Arg;\nimport com.pkg.Outer;\n",
        "import com.pkg.Box;\nimport com.pkg.Iface;\nimport com.wild.*;\n",
        "import static com.swild.Helpers.*;\n",
        "class T implements Iface {\n",
        "    int Box;\n    int Iface;\n",
        "    Object qualNew(Outer h) { return h.new Inner<Arg>(); }\n",
        "    Object qualNewShadowed(Outer h) { return h.new Inner(); }\n",
        "    Object fqCtorRef() { return (java.util.function.Supplier<Object>) java.util.ArrayList::new; }\n",
        "    Object outerCtorRef() { return (java.util.function.Supplier<Object>) Outer.Inner::new; }\n",
        "    Object shadowedBoxCtorRef() { return (java.util.function.Supplier<Object>) Box::new; }\n",
        "    void shadowedIfaceSuperCall() { Iface.super.bar(); }\n",
        "    Object shadowedIfaceSuperRef() { return (Runnable) Iface.super::defm; }\n",
        "    void shadowedIfaceThisCall() { Iface.this.bar(); }\n",
        "}\n",
    );
    let qn = deps_of(src, "T.qualNew");
    assert!(
        !qn.contains("import:com.other.Inner")
            && qn.contains("import:com.other.Arg")
            && qn.contains("call:*.Inner"),
        "{qn:?}"
    );
    let qns = deps_of(src, "T.qualNewShadowed");
    assert!(
        !qns.contains("import:com.other.Inner")
            && !qns.contains("import:com.wild.*")
            && qns.contains("call:*.Inner"),
        "{qns:?}"
    );
    assert!(deps_of(src, "T.fqCtorRef").contains("call:java.util.ArrayList"));
    let outer = deps_of(src, "T.outerCtorRef");
    assert!(
        outer.contains("call:com.pkg.Outer.Inner") && outer.contains("import:com.pkg.Outer"),
        "{outer:?}"
    );
    let box_ref = deps_of(src, "T.shadowedBoxCtorRef");
    assert!(
        box_ref.contains("call:com.pkg.Box") && box_ref.contains("import:com.pkg.Box"),
        "{box_ref:?}"
    );
    let super_call = deps_of(src, "T.shadowedIfaceSuperCall");
    assert!(
        super_call.contains("import:com.pkg.Iface")
            && super_call.contains("call:com.pkg.Iface.super.bar"),
        "{super_call:?}"
    );
    let super_ref = deps_of(src, "T.shadowedIfaceSuperRef");
    assert!(
        super_ref.contains("import:com.pkg.Iface")
            && super_ref.contains("call:com.pkg.Iface.super.defm"),
        "{super_ref:?}"
    );
    let this_call = deps_of(src, "T.shadowedIfaceThisCall");
    assert!(
        this_call.contains("import:com.pkg.Iface")
            && this_call.contains("call:com.pkg.Iface.this.bar"),
        "{this_call:?}"
    );
}

#[test]
fn test_java_field_shadowed_box_wildcard_and_multi_static_iface_super() {
    // Field-shadowed Box::new without single-type import retains type wildcard
    let wc_src = concat!(
        "import com.ext.*;\n",
        "class W {\n",
        "    int Box;\n",
        "    Object ctorRef() { return (java.util.function.Supplier<Object>) Box::new; }\n",
        "}\n",
    );
    let wc_deps = deps_of(wc_src, "W.ctorRef");
    assert!(
        wc_deps.contains("import:com.ext.*"),
        "Box::new wildcard: {wc_deps:?}"
    );

    // Field-shadowed multi-static Iface.super.bar() and Iface.super::defm emit all candidates
    let ms_src = concat!(
        "import static pkg.a.Outer.Iface;\n",
        "import static pkg.b.Outer.Iface;\n",
        "class M {\n",
        "    int Iface;\n",
        "    void call() { Iface.super.bar(); }\n",
        "    Object ref() { return (Runnable) Iface.super::defm; }\n",
        "}\n",
    );
    let ms_call = deps_of(ms_src, "M.call");
    let ms_ref = deps_of(ms_src, "M.ref");
    assert!(
        ms_call.contains("call:pkg.a.Outer.Iface.super.bar"),
        "{ms_call:?}"
    );
    assert!(
        ms_call.contains("call:pkg.b.Outer.Iface.super.bar"),
        "{ms_call:?}"
    );
    assert!(
        ms_ref.contains("call:pkg.a.Outer.Iface.super.defm"),
        "{ms_ref:?}"
    );
    assert!(
        ms_ref.contains("call:pkg.b.Outer.Iface.super.defm"),
        "{ms_ref:?}"
    );
}

#[test]
fn test_java_pass41_single_type_and_static_imports_retain_both_in_ambiguous_position() {
    // Arrange (Pass 41 #7): in expression/qualifier position, single-static import may be a field
    // (JLS §6.5.2 beats single-type import) or a method (JLS §6.5.7.1 does not); type-only
    // positions resolve strictly to single-type imports.
    let single_src = concat!(
        "package p;\n",
        "import other.FooStatic;\n",
        "import static p.ImpPrec.H.FooStatic;\n",
        "class ImpPrec3 {\n",
        "    int shadowed() { int FooStatic = 0; return FooStatic; }\n",
        "    void m() { FooStatic.bar(); }\n",
        "    void m2() { FooStatic.bar(); FooStatic.bar(); }\n",
        "    Runnable mref() { return FooStatic::bar; }\n",
        "    Object ctor() { return new FooStatic(); }\n",
        "    Object ctorRef() { return (java.util.function.Supplier<Object>) FooStatic::new; }\n",
        "    void superCall() { FooStatic.super.bar(); }\n",
        "    void thisCall() { FooStatic.this.bar(); }\n",
        "}\n",
        "class ImpPrecShadow {\n",
        "    int FooStatic;\n",
        "    void m() { FooStatic.bar(); }\n",
        "}\n",
    );
    let multi_body = concat!(
        "class ImpPrecMulti {\n",
        "    void m() { Foo.bar(); }\n",
        "}\n",
    );
    let multi_ab = format!(
        "import other.Foo;\nimport static p.H1.Foo;\nimport static p.H2.Foo;\n{multi_body}"
    );
    let multi_ba = format!(
        "import static p.H2.Foo;\nimport other.Foo;\nimport static p.H1.Foo;\n{multi_body}"
    );

    // Act & Assert
    for sel in ["ImpPrec3.m", "ImpPrec3.m2", "ImpPrec3.mref"] {
        let d = deps_of(single_src, sel);
        for expected in [
            "call:p.ImpPrec.H.FooStatic.bar",
            "call:other.FooStatic.bar",
            "import:static p.ImpPrec.H.FooStatic",
            "import:other.FooStatic",
        ] {
            assert!(d.contains(expected), "{sel} missing {expected}: {d:?}");
        }
    }
    for (sel, expected_call) in [
        ("ImpPrec3.ctor", "call:other.FooStatic"),
        ("ImpPrec3.ctorRef", "call:other.FooStatic"),
        ("ImpPrec3.superCall", "call:other.FooStatic.super.bar"),
        ("ImpPrec3.thisCall", "call:other.FooStatic.this.bar"),
    ] {
        let d = deps_of(single_src, sel);
        assert!(d.contains(expected_call), "{sel}: {d:?}");
        assert!(
            !d.contains("p.ImpPrec.H.FooStatic"),
            "type-only {sel} leaked static import: {d:?}"
        );
    }
    let sh = deps_of(single_src, "ImpPrecShadow.m");
    assert!(
        !sh.contains("p.ImpPrec.H.FooStatic") && !sh.contains("other.FooStatic"),
        "field shadow leaked import: {sh:?}"
    );

    let dm_ab = deps_of(&multi_ab, "ImpPrecMulti.m");
    let dm_ba = deps_of(&multi_ba, "ImpPrecMulti.m");
    assert_eq!(dm_ab, dm_ba);
    for expected in [
        "call:p.H1.Foo.bar",
        "call:p.H2.Foo.bar",
        "call:other.Foo.bar",
        "import:static p.H1.Foo",
        "import:static p.H2.Foo",
        "import:other.Foo",
    ] {
        assert!(
            dm_ab.contains(expected),
            "multi missing {expected}: {dm_ab:?}"
        );
    }
}

#[test]
fn test_java_pass42_jls_6_5_2_static_field_under_type_shadows() {
    // Arrange (Pass 42 #9): in ambiguous qualifier positions, static-imported fields beat
    // `<Foo>`, member `static class Foo`, and local `class Foo` (JLS §6.5.2).
    let src = concat!(
        "import static pkg.Holder.Foo;\n",
        "class TypeParamHost<Foo> {\n",
        "    void call() { Foo.bar(); }\n",
        "    Runnable mref() { return Foo::bar; }\n",
        "}\n",
        "class MemberTypeHost {\n",
        "    static class Foo { static void bar() {} }\n",
        "    void call() { Foo.bar(); }\n",
        "    Runnable mref() { return Foo::bar; }\n",
        "}\n",
        "class LocalTypeHost {\n",
        "    void call() {\n",
        "        class Foo { static void bar() {} }\n",
        "        Foo.bar();\n",
        "    }\n",
        "}\n",
    );

    // Act & Assert: type param `<Foo>` alone emits static import WITHOUT bogus `call:Foo.bar`
    for sel in ["TypeParamHost.call", "TypeParamHost.mref"] {
        let d = deps_of(src, sel);
        assert!(d.contains("call:pkg.Holder.Foo.bar"), "{sel}: {d:?}");
        assert!(d.contains("import:static pkg.Holder.Foo"), "{sel}: {d:?}");
        assert!(
            !d.contains("call:Foo.bar"),
            "{sel} emitted bogus type-param call: {d:?}"
        );
    }
    // Member & local `class Foo` retain BOTH static candidate and local `call:Foo.bar`
    for sel in [
        "MemberTypeHost.call",
        "MemberTypeHost.mref",
        "LocalTypeHost.call",
    ] {
        let d = deps_of(src, sel);
        assert!(d.contains("call:pkg.Holder.Foo.bar"), "{sel}: {d:?}");
        assert!(d.contains("import:static pkg.Holder.Foo"), "{sel}: {d:?}");
        assert!(
            d.contains("call:Foo.bar"),
            "{sel} dropped local type call: {d:?}"
        );
    }
}

#[test]
fn test_java_pass42_chained_qualified_this_and_super_and_qualified_new_expr_only() {
    // Arrange (Pass 42 #33 & #34)
    let src_this_super = concat!(
        "import pkg.Outer;\n",
        "class Sub {\n",
        "    int Outer;\n",
        "    void superInnerCall() { Outer.super.inner.bar(); }\n",
        "    void thisInnerCall() { Outer.this.inner.bar(); }\n",
        "    Runnable superInnerRef() { return Outer.super.inner::bar; }\n",
        "    Runnable thisInnerRef() { return Outer.this.inner::bar; }\n",
        "    Object superInnerNew() { return Outer.super.inner.new Deep(); }\n",
        "    Object thisInnerNew() { return Outer.this.inner.new Deep(); }\n",
        "}\n",
    );
    let src_qual_new = concat!(
        "import pkg.Holder;\n",
        "import static other.Box.StaticHolder;\n",
        "import static other.Box.Dual;\n",
        "import pkg.Dual;\n",
        "class QualNew {\n",
        "    static class StaticHolder {}\n",
        "    Object typeImportOnly() { return Holder.new Inner(); }\n",
        "    Object staticUnderTypeShadow() { return StaticHolder.new Inner(); }\n",
        "    Object bothImports() { return Dual.new Inner(); }\n",
        "    Object valueShadowed() { Object StaticHolder = null; return StaticHolder.new Inner(); }\n",
        "    Object thisQualNew() { return Holder.this.new Inner(); }\n",
        "}\n",
    );

    // Act & Assert (#33)
    for (sel, expected) in [
        ("Sub.superInnerCall", "call:pkg.Outer.super.inner.bar"),
        ("Sub.thisInnerCall", "call:pkg.Outer.this.inner.bar"),
        ("Sub.superInnerRef", "call:pkg.Outer.super.inner.bar"),
        ("Sub.thisInnerRef", "call:pkg.Outer.this.inner.bar"),
        ("Sub.superInnerNew", "call:pkg.Outer.super.inner.Deep"),
        ("Sub.thisInnerNew", "call:pkg.Outer.this.inner.Deep"),
    ] {
        let d = deps_of(src_this_super, sel);
        assert!(d.contains(expected), "{sel} missing {expected}: {d:?}");
        assert!(
            d.contains("import:pkg.Outer"),
            "{sel} missing import: {d:?}"
        );
    }

    // Act & Assert (#34)
    let type_only = deps_of(src_qual_new, "QualNew.typeImportOnly");
    assert_eq!(type_only, "call:*.Inner");

    let static_sh = deps_of(src_qual_new, "QualNew.staticUnderTypeShadow");
    assert!(
        static_sh.contains("call:other.Box.StaticHolder.Inner"),
        "{static_sh:?}"
    );
    assert!(
        static_sh.contains("import:static other.Box.StaticHolder"),
        "{static_sh:?}"
    );
    assert!(
        !static_sh.contains("call:StaticHolder.Inner"),
        "{static_sh:?}"
    );

    let both = deps_of(src_qual_new, "QualNew.bothImports");
    assert!(both.contains("call:other.Box.Dual.Inner"), "{both:?}");
    assert!(both.contains("import:static other.Box.Dual"), "{both:?}");
    assert!(!both.contains("pkg.Dual"), "{both:?}");

    let val_sh = deps_of(src_qual_new, "QualNew.valueShadowed");
    assert_eq!(val_sh, "call:*.Inner");

    let this_qn = deps_of(src_qual_new, "QualNew.thisQualNew");
    assert!(
        this_qn.contains("call:pkg.Holder.this.Inner"),
        "{this_qn:?}"
    );
    assert!(this_qn.contains("import:pkg.Holder"), "{this_qn:?}");
}
