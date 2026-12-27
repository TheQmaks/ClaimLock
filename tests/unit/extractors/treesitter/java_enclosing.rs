use std::fmt::Write as _;
use std::time::{Duration, Instant};

use crate::extractors::languages::{LanguageId, parse_source};
use crate::extractors::treesitter::{ParsedSource, extract_from_tree_cached};
use crate::models::SliceKind;

fn extract_java_deps(src: &str, sel: &str) -> String {
    let parsed = ParsedSource::new(
        LanguageId::Java,
        src.to_owned(),
        parse_source(LanguageId::Java, src).unwrap(),
    );
    extract_from_tree_cached(&parsed, Some(sel), SliceKind::Deps, "Test.java")
        .unwrap()
        .canonical
}

#[test]
fn test_java_enclosing_class_members_shadow_static_and_type_imports_in_deps() {
    // Arrange (L4): enclosing class defines `helper()` and `FLAG`, shadowing unused static imports.
    let make_src = |pkg: &str| {
        format!(
            concat!(
                "import static {pkg}.Util.helper;\n",
                "import static {pkg}.Util.FLAG;\n",
                "import static {pkg}.Util.remote;\n",
                "class Box {{\n",
                "    static int FLAG = 1;\n",
                "    static void helper() {{}}\n",
                "    void runLocal() {{ helper(); int x = FLAG; }}\n",
                "    void runRemote() {{ remote(); }}\n",
                "}}\n",
            ),
            pkg = pkg,
        )
    };
    let s1 = make_src("com.a");
    let s2 = make_src("com.b");

    // Act
    let local1 = extract_java_deps(&s1, "Box.runLocal");
    let local2 = extract_java_deps(&s2, "Box.runLocal");
    let remote1 = extract_java_deps(&s1, "Box.runRemote");
    let remote2 = extract_java_deps(&s2, "Box.runRemote");

    // Assert
    assert_eq!(local1, "call:helper");
    assert_eq!(local1, local2);
    assert_eq!(
        remote1,
        "call:com.a.Util.remote\nimport:static com.a.Util.remote"
    );
    assert_ne!(remote1, remote2);
}

#[test]
fn test_java_deep_nested_blocks_and_classes_extract_deps_linearly() {
    // Arrange (T2): depth-60 nested blocks and 60 nested classes with many calls/idents
    let mut deep_if = String::from(
        "package p;\nimport static java.lang.Math.max;\nclass J {\n    int target(int z, int c, int d) {\n",
    );
    for _ in 0..60 {
        deep_if.push_str("if (z > 0) {\n");
    }
    for i in 0..200 {
        writeln!(deep_if, "int v{i} = max(c, d) + z;").unwrap();
    }
    for _ in 0..60 {
        deep_if.push_str("}\n");
    }
    deep_if.push_str("return 0;\n    }\n}\n");

    let mut deep_cls = String::from("package p;\nimport static java.lang.Math.max;\n");
    for i in 0..60 {
        writeln!(deep_cls, "class C{i} {{").unwrap();
    }
    deep_cls.push_str("int run(int c, int d) {\n");
    for i in 0..200 {
        writeln!(deep_cls, "int v{i} = max(c, d);").unwrap();
    }
    deep_cls.push_str("return 0;\n}\n");
    for _ in 0..60 {
        deep_cls.push_str("}\n");
    }

    // Act
    let start = Instant::now();
    let d_if = extract_java_deps(&deep_if, "J.target");
    let d_cls = extract_java_deps(&deep_cls, "C0");
    let elapsed = start.elapsed();

    // Assert
    assert_eq!(
        d_if,
        "call:java.lang.Math.max\nimport:static java.lang.Math.max"
    );
    assert_eq!(
        d_cls,
        "call:java.lang.Math.max\nimport:static java.lang.Math.max"
    );
    assert!(
        elapsed < Duration::from_secs(8),
        "deep Java deps extraction regressed to non-linear time: {elapsed:?}"
    );
}

#[test]
fn test_java_extends_enum_local_class_local_var_and_callee_shadowing() {
    // Arrange (Pass 35 #11)
    let src_extends = concat!(
        "import com.real.Base;\n",
        "import com.wild.*;\n",
        "class Sub extends Base {\n",
        "    static class Base {}\n",
        "    Base make() { return new Base(); }\n",
        "}\n",
    );
    let src_enum = concat!(
        "import static com.a.Util.helper;\n",
        "enum E {\n",
        "    A {\n",
        "        void helper() {}\n",
        "        void run() { helper(); }\n",
        "    };\n",
        "}\n",
    );
    let src_locals = concat!(
        "import com.a.Foo;\n",
        "import com.a.Helper;\n",
        "import static com.a.Util.FLAG;\n",
        "class Host {\n",
        "    static class Inner { static void run() {} }\n",
        "    static Object FLAG = null;\n",
        "    void shadowTypes() {\n",
        "        class Foo { static void run() {} }\n",
        "        Foo f = new Foo();\n",
        "        Foo.run();\n",
        "        Inner.run();\n",
        "        new Inner();\n",
        "        Runnable r = Inner::run;\n",
        "    }\n",
        "    void shadowValues(Object Helper) {\n",
        "        FLAG.run();\n",
        "        Helper.run();\n",
        "        Foo();\n",
        "    }\n",
        "}\n",
    );

    // Act
    let ext_deps = extract_java_deps(src_extends, "Sub");
    let enum_deps = extract_java_deps(src_enum, "E");
    let types_deps = extract_java_deps(src_locals, "Host.shadowTypes");
    let vals_deps = extract_java_deps(src_locals, "Host.shadowValues");

    // Assert: `extends Base` still resolves to `com.real.Base` even though `Sub` declares `static class Base`
    assert!(
        ext_deps.contains("import:com.real.Base"),
        "extends Base dropped import:\n{ext_deps}"
    );
    assert!(
        !ext_deps.contains("call:com.real.Base"),
        "body `new Base()` should bind inner Base, not com.real.Base:\n{ext_deps}"
    );
    // Assert: enum constant body `helper()` shadows static import
    assert_eq!(enum_deps, "call:helper");
    // Assert: local class `Foo` and member `Inner` shadow `com.a.Foo` / imports in callees & refs
    assert!(!types_deps.contains("com.a.Foo"), "got:\n{types_deps}");
    assert!(types_deps.contains("call:Foo"), "got:\n{types_deps}");
    assert!(types_deps.contains("call:Foo.run"), "got:\n{types_deps}");
    assert!(types_deps.contains("call:Inner.run"), "got:\n{types_deps}");
    assert!(types_deps.contains("call:Inner"), "got:\n{types_deps}");
    // Assert: shadowed `FLAG` field and `Helper` param don't resolve to imports; unqualified `Foo()` doesn't hijack type import
    assert!(!vals_deps.contains("com.a."), "got:\n{vals_deps}");
    assert!(vals_deps.contains("call:*.run"), "got:\n{vals_deps}");
    assert!(vals_deps.contains("call:Foo"), "got:\n{vals_deps}");
}

#[test]
fn test_java_pass36_deferred_for_instanceof_switch_patterns_record_header_and_no_import_drift() {
    // Arrange (Pass 36 #13, #14b, #14c, #15)
    let src_defer = concat!(
        "import static pkg.Data.items;\n",
        "import static pkg.Data.val;\n",
        "import static pkg.Data.s;\n",
        "class Defer {\n",
        "    void forLoop() { for (String items : items) { System.out.println(items); } }\n",
        "    void inst(Object o) { if (val instanceof String val && val.isEmpty()) { System.out.println(val); } }\n",
        "    void sw(Object obj) {\n",
        "        switch (obj) {\n",
        "            case String s: System.out.println(s); break;\n",
        "            case Integer i: System.out.println(s); break;\n",
        "            default: break;\n",
        "        }\n",
        "    }\n",
        "}\n",
    );
    let src_static_type = concat!(
        "import static other.Util.Foo;\n",
        "class A {\n",
        "    static class Foo { static void bar() {} }\n",
        "    void callMethod() { Foo.bar(); }\n",
        "    Runnable methodRef() { return Foo::bar; }\n",
        "    Object bareField() { return Foo; }\n",
        "}\n",
    );
    let src_rec = concat!(
        "import pkg.Data.Foo;\n",
        "import pkg.Data.Iface;\n",
        "record RecHeader(Foo x) implements Iface {\n",
        "    static class Foo { int own = 1; }\n",
        "}\n",
    );
    let no_imp = "class A { void m(Object X) { X.notify(); } }\n";
    let with_imp = "import java.util.List;\nclass A { void m(Object X) { X.notify(); } }\n";

    // Act & Assert (#13)
    let for_deps = extract_java_deps(src_defer, "Defer.forLoop");
    let inst_deps = extract_java_deps(src_defer, "Defer.inst");
    let sw_deps = extract_java_deps(src_defer, "Defer.sw");
    assert!(
        for_deps.contains("import:static pkg.Data.items"),
        "{for_deps}"
    );
    assert!(
        inst_deps.contains("import:static pkg.Data.val"),
        "{inst_deps}"
    );
    assert!(sw_deps.contains("import:static pkg.Data.s"), "{sw_deps}");

    // Act & Assert (Pass 36 #14b corrected by Pass 42 #9 per JLS §6.5.2): in ambiguous
    // qualifier positions, a static-imported field beats member `static class Foo`, so retain both
    // the static-import candidate and local `call:Foo.bar`.
    let call_deps = extract_java_deps(src_static_type, "A.callMethod");
    let ref_deps = extract_java_deps(src_static_type, "A.methodRef");
    let bare_deps = extract_java_deps(src_static_type, "A.bareField");
    assert!(
        call_deps.contains("call:Foo.bar")
            && call_deps.contains("call:other.Util.Foo.bar")
            && call_deps.contains("import:static other.Util.Foo"),
        "{call_deps}"
    );
    assert!(
        ref_deps.contains("call:Foo.bar")
            && ref_deps.contains("call:other.Util.Foo.bar")
            && ref_deps.contains("import:static other.Util.Foo"),
        "{ref_deps}"
    );
    assert!(
        bare_deps.contains("import:static other.Util.Foo"),
        "{bare_deps}"
    );

    // Act & Assert (#14c): record header sees own member type `Foo`, while `implements Iface` stays external
    let record_deps = extract_java_deps(src_rec, "RecHeader");
    assert!(
        !record_deps.contains("import:pkg.Data.Foo"),
        "{record_deps}"
    );
    assert!(
        record_deps.contains("import:pkg.Data.Iface"),
        "{record_deps}"
    );

    // Act & Assert (#15): adding unrelated import causes zero drift on `X.notify()`
    let d1 = extract_java_deps(no_imp, "A.m");
    let d2 = extract_java_deps(with_imp, "A.m");
    assert_eq!(d1, "call:*.notify");
    assert_eq!(d1, d2);
}

#[test]
fn test_java_pass37_pattern_boundaries_local_record_annotations_and_var_inference() {
    // Arrange (Pass 37 #13, #30, #36)
    let src_pat = concat!(
        "import static pkg.Data.s;\n",
        "import static pkg.Data.x;\n",
        "import pkg.Data.LocalR;\n",
        "class Pat {\n",
        "    int ifElse(Object o) { if (o instanceof String s) { return s.length(); } else { return s.length(); } }\n",
        "    int ternaryAlt(Object o) { return (o instanceof String s) ? s.length() : s.length(); }\n",
        "    int afterAnd(Object o) { boolean b = (o instanceof String s) && !s.isEmpty(); return s.length(); }\n",
        "    int negated(Object o) { if (!(o instanceof String s)) { return s.length(); } return 0; }\n",
        "    int localRecord() { record LocalR(int x) {} LocalR r = new LocalR(1); return x; }\n",
        "}\n",
    );
    let src_ns = concat!(
        "import pkg.MyAnno;\n",
        "import pkg.Foo;\n",
        "import pkg.Rec;\n",
        "import static pkg.Util.Foo;\n",
        "class Ns {\n",
        "    int MyAnno = 1;\n",
        "    @MyAnno void annoMethod() {}\n",
        "    int bareValue() { return Foo; }\n",
        "    int recPat(Object o, int Rec) { if (o instanceof Rec(int a)) { return a; } return Rec; }\n",
        "}\n",
    );
    let src_var = concat!(
        "import static pkg.Util.var;\n",
        "class VarTest {\n",
        "    int m() { var x = 1; return x; }\n",
        "}\n",
    );

    // Act & Assert (#13)
    for sel in [
        "Pat.ifElse",
        "Pat.ternaryAlt",
        "Pat.afterAnd",
        "Pat.negated",
    ] {
        let deps = extract_java_deps(src_pat, sel);
        assert!(
            deps.contains("import:static pkg.Data.s"),
            "{sel} leaked pattern variable s: {deps:?}"
        );
    }
    let lr = extract_java_deps(src_pat, "Pat.localRecord");
    assert!(
        lr.contains("import:static pkg.Data.x"),
        "localRecord leaked component param x: {lr:?}"
    );
    assert!(
        !lr.contains("import:pkg.Data.LocalR"),
        "localRecord failed to shadow LocalR type: {lr:?}"
    );

    // Act & Assert (#30)
    let anno = extract_java_deps(src_ns, "Ns.annoMethod");
    assert!(anno.contains("import:pkg.MyAnno"), "{anno:?}");
    let bare = extract_java_deps(src_ns, "Ns.bareValue");
    assert!(bare.contains("import:static pkg.Util.Foo"), "{bare:?}");
    assert!(!bare.contains("import:pkg.Foo"), "{bare:?}");
    let rec_pat = extract_java_deps(src_ns, "Ns.recPat");
    assert!(rec_pat.contains("import:pkg.Rec"), "{rec_pat:?}");

    // Act & Assert (#36)
    assert_eq!(extract_java_deps(src_var, "VarTest.m"), "");
}

#[test]
fn test_java_pass38_qualified_annotations_retain_single_type_import() {
    // Arrange (Pass 38 #3): `@KnownOuter.InnerAnno` parses name as `scoped_identifier`
    let src = concat!(
        "import com.pkg.KnownOuter;\n",
        "import static com.pkg.Vals.VAL;\n",
        "class Ann {\n",
        "    @KnownOuter.InnerAnno\n",
        "    public int annoOnly() { return 1; }\n",
        "    @KnownOuter.InnerAnno(VAL)\n",
        "    public int annoWithVal() { return 2; }\n",
        "}\n",
    );

    // Act & Assert
    assert_eq!(
        extract_java_deps(src, "Ann.annoOnly"),
        "import:com.pkg.KnownOuter"
    );
    assert_eq!(
        extract_java_deps(src, "Ann.annoWithVal"),
        "import:com.pkg.KnownOuter\nimport:static com.pkg.Vals.VAL"
    );
}

#[test]
fn test_java_pass39_try_with_resources_and_module_info_scoping() {
    // Arrange (Pass 39 #27 & #32)
    let twr = concat!(
        "import static pkg.Data.r;\n",
        "import static pkg.Data.*;\n",
        "class Twr {\n",
        "    int inCatch() { try (var r = open()) { return r.hashCode(); } catch (Exception e) { return r; } }\n",
        "    int inFinally() { try (var r = open()) { return 1; } finally { use(r); } }\n",
        "    int inBody() { try (var r = open()) { return r.hashCode(); } }\n",
        "    static int open() { return 1; }\n",
        "    static void use(int x) {}\n",
        "}\n",
    );
    let mod_src = concat!(
        "import com.pkg.Service;\n",
        "import com.pkg.Impl;\n",
        "import static com.swild.Helpers.*;\n",
        "import static com.s.modName;\n",
        "module modName {\n",
        "    requires other.mod;\n",
        "    exports com.out;\n",
        "    opens com.open to modName;\n",
        "    uses Service;\n",
        "    provides Service with Impl;\n",
        "}\n",
    );

    // Act & Assert (#27)
    let c = extract_java_deps(twr, "Twr.inCatch");
    let f = extract_java_deps(twr, "Twr.inFinally");
    let b = extract_java_deps(twr, "Twr.inBody");
    assert!(c.contains("import:static pkg.Data.r"), "inCatch: {c:?}");
    assert!(f.contains("import:static pkg.Data.r"), "inFinally: {f:?}");
    assert!(!b.contains("pkg.Data"), "inBody: {b:?}");

    // Act & Assert (#32)
    let md = extract_java_deps(mod_src, "modName");
    assert!(md.contains("import:com.pkg.Service"), "module deps: {md:?}");
    assert!(md.contains("import:com.pkg.Impl"), "module deps: {md:?}");
    assert!(!md.contains("com.swild.Helpers"), "module deps: {md:?}");
    assert!(!md.contains("com.s.modName"), "module deps: {md:?}");
}

#[test]
fn test_java_pass40_memleft2_pattern_spine_avoids_heap_amplification() {
    fn balanced_and(items: &[String]) -> String {
        if items.len() == 1 {
            return items[0].clone();
        }
        let mid = items.len() / 2;
        format!(
            "({} && {})",
            balanced_and(&items[..mid]),
            balanced_and(&items[mid..])
        )
    }

    // Arrange (Pass 40 #3): left-leaning `&&` spine of depth L above a balanced `&&` tree of M
    // `instanceof String v_...` nodes with long K-byte names (modeled on MemLeft2).
    const L: usize = 180;
    const M: usize = 256;
    const K: usize = 512;
    let pad = "a".repeat(K);
    let leaves: Vec<String> = (0..M)
        .map(|i| format!("(o instanceof String v_{i}_{pad})"))
        .collect();
    let mut expr = balanced_and(&leaves);
    for i in 0..L {
        let tail = if i == L - 1 {
            format!("v_0_{pad}.length() > 0")
        } else {
            "f".to_owned()
        };
        expr = format!("{expr} && {tail}");
    }
    let src = format!(
        "import static pkg.Data.*;\nclass MemLeft2 {{\n    boolean run(Object o, boolean f) {{\n        return {expr};\n    }}\n}}\n"
    );

    // Act
    let start = Instant::now();
    let deps = extract_java_deps(&src, "MemLeft2.run");
    let elapsed = start.elapsed();

    // Assert
    assert!(
        !deps.contains("pkg.Data"),
        "expected v_0 to shadow static wildcard, got: {deps:?}"
    );
    assert!(
        elapsed < Duration::from_secs(8),
        "MemLeft2 pattern spine extraction took too long: {elapsed:?}"
    );
}

#[test]
fn test_java_pass42_record_implements_single_static_sibling_enum_and_compact_source() {
    // Arrange (Pass 42 #11 & #35)
    let rec_src = concat!(
        "import static pkg.Data.x;\n",
        "import pkg.Ann;\n",
        "import pkg.Iface;\n",
        "record R(int x) implements @Ann(x) Iface {}\n",
    );
    let sibling_src = concat!(
        "import pkg.Sibling;\n",
        "class Sibling {}\n",
        "class User { Sibling field; }\n",
    );
    let enum_src = concat!(
        "import static pkg.Helpers.values;\n",
        "import static pkg.Helpers.valueOf;\n",
        "import static pkg.Helpers.*;\n",
        "enum Color {\n",
        "    RED;\n",
        "    Color[] all() { return values(); }\n",
        "    Color parse(String n) { return valueOf(n); }\n",
        "}\n",
    );
    let compact_src = concat!(
        "import static pkg.Helpers.helper;\n",
        "import static pkg.Helpers.secret;\n",
        "int secret = 1;\n",
        "void helper() {}\n",
        "void main() { helper(); int y = secret; }\n",
    );

    // Act & Assert (#11): single-static import `x` retained in `implements @Ann(x)`
    let rec_deps = extract_java_deps(rec_src, "R");
    assert!(
        rec_deps.contains("import:static pkg.Data.x"),
        "{rec_deps:?}"
    );

    // Act & Assert (#35a): sibling top-level type suppresses external type import
    let sib_deps = extract_java_deps(sibling_src, "User");
    assert!(!sib_deps.contains("import:pkg.Sibling"), "{sib_deps:?}");

    // Act & Assert (#35b): enum implicit `values()` / `valueOf()` shadow static imports & wildcards
    for sel in ["Color.all", "Color.parse"] {
        let d = extract_java_deps(enum_src, sel);
        assert!(!d.contains("pkg.Helpers"), "{sel}: {d:?}");
    }

    // Act & Assert (#35c): Java 25 compact source file top-level members shadow static imports
    let compact_deps = extract_java_deps(compact_src, "main");
    assert!(
        !compact_deps.contains("pkg.Helpers"),
        "compact source main: {compact_deps:?}"
    );
}
