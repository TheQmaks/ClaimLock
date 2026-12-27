use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use tempfile::TempDir;

use crate::errors::ClaimLockError;
use crate::extractors::languages::{LanguageId, parse_source};
use crate::extractors::treesitter::tests::{TreeSitterExtractor, extract_ok};
use crate::extractors::treesitter::{ParsedSource, extract_from_tree_cached};
use crate::models::{IssueKind, SliceKind};

fn write_scoped_wildcard_fixture(dir: &Path) -> PathBuf {
    let java_f = dir.join("ScopedWildcards.java");
    fs::write(
        &java_f,
        concat!(
            "package com.example;\n",
            "import com.ext.*;\n",
            "import static com.util.Helpers.*;\n",
            "class SiblingGeneric<T> {\n",
            "    T own(T x) { return x; }\n",
            "}\n",
            "class Consumer {\n",
            "    <U> U identity(U x) { return x; }\n",
            "    void usesExternalT(T x) {}\n",
            "    void usesExternalU(U x) {}\n",
            "    Object usesBothWildcards(ExternalType x) {\n",
            "        return helperCall(x);\n",
            "    }\n",
            "}\n",
            "class PureGenericMethods {\n",
            "    <V> V wrap(V v) { return v; }\n",
            "}\n",
        ),
    )
    .unwrap();
    java_f
}

#[test]
fn test_java_wildcard_type_params_are_lexically_scoped_and_do_not_leak_from_siblings() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let java_f = write_scoped_wildcard_fixture(dir.path());
    let deps_for = |sel: &str| {
        extract_ok(&java_f, "ScopedWildcards.java", Some(sel), SliceKind::Deps)
            .canonical
            .lines()
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };

    // Act
    let external_from_sibling_class = deps_for("Consumer.usesExternalT");
    let external_from_sibling_method = deps_for("Consumer.usesExternalU");
    let enclosing_class_param = deps_for("SiblingGeneric.own");
    let own_method_param = deps_for("Consumer.identity");
    let pure_generic_class = deps_for("PureGenericMethods");
    let both_wildcards = deps_for("Consumer.usesBothWildcards");

    // Assert
    assert!(
        external_from_sibling_class
            .iter()
            .any(|l| l == "import:com.ext.*"),
        "sibling class <T> must not suppress wildcard retention; got: {external_from_sibling_class:?}"
    );
    assert!(
        external_from_sibling_method
            .iter()
            .any(|l| l == "import:com.ext.*"),
        "sibling method <U> must not suppress wildcard retention; got: {external_from_sibling_method:?}"
    );
    assert!(
        !enclosing_class_param
            .iter()
            .any(|l| l == "import:com.ext.*"),
        "enclosing class <T> should suppress spurious wildcard retention; got: {enclosing_class_param:?}"
    );
    assert!(
        !own_method_param.iter().any(|l| l == "import:com.ext.*"),
        "method's own <U> should suppress spurious wildcard retention; got: {own_method_param:?}"
    );
    assert!(
        !pure_generic_class.iter().any(|l| l == "import:com.ext.*"),
        "class containing only a generic method <V> should not retain unused wildcard; got: {pure_generic_class:?}"
    );
    assert!(
        both_wildcards.iter().any(|l| l == "import:com.ext.*")
            && both_wildcards
                .iter()
                .any(|l| l == "import:static com.util.Helpers.*"),
        "short-circuiting after both unresolved type and static call must retain both wildcards; got: {both_wildcards:?}"
    );
}

#[test]
fn test_deep_java_field_access_chains_and_wildcard_root_detection() {
    // Arrange: within-depth (200-segment) and over-depth (4,000-segment) Java `field_access`
    // chains with `import foo.*;` plus unresolved type roots.
    let dir = TempDir::new().unwrap();
    let java_deep = dir.path().join("DeepChain.java");
    let tail_200 = ".a".repeat(200);
    let tail_4000 = ".a".repeat(4_000);
    fs::write(
        &java_deep,
        format!(
            concat!(
                "package com.example;\n",
                "import foo.*;\n",
                "public class DeepChain {{\n",
                "    Object deepField(Object a) {{\n",
                "        return a{tail_ok};\n",
                "    }}\n",
                "    Object deepCall(Object a) {{\n",
                "        return a{tail_ok}.g();\n",
                "    }}\n",
                "    Object tooDeepField(Object a) {{\n",
                "        return a{tail_over};\n",
                "    }}\n",
                "    Object tooDeepCall(Object a) {{\n",
                "        return a{tail_over}.g();\n",
                "    }}\n",
                "    Object unresolvedRoot() {{\n",
                "        return UnknownType.x.y.z;\n",
                "    }}\n",
                "    Object unresolvedScopedMethodRef() {{\n",
                "        return (java.util.function.Supplier<Object>) UnknownOuter<String>.Inner::make;\n",
                "    }}\n",
                "    Object unresolvedGenericMethodRef() {{\n",
                "        return (java.util.function.Supplier<Object>) UnknownBox<String>::create;\n",
                "    }}\n",
                "}}\n",
            ),
            tail_ok = tail_200,
            tail_over = tail_4000,
        ),
    )
    .unwrap();

    // Act
    let deps_for =
        |sel: &str| extract_ok(&java_deep, "DeepChain.java", Some(sel), SliceKind::Deps).canonical;
    let over_field = TreeSitterExtractor
        .extract(
            &java_deep,
            "DeepChain.java",
            Some("DeepChain.tooDeepField"),
            SliceKind::Deps,
        )
        .unwrap_err();
    let over_call = TreeSitterExtractor
        .extract(
            &java_deep,
            "DeepChain.java",
            Some("DeepChain.tooDeepCall"),
            SliceKind::Deps,
        )
        .unwrap_err();

    // Assert
    assert_eq!(deps_for("DeepChain.deepField"), "");
    assert_eq!(deps_for("DeepChain.deepCall"), "call:*.g");
    assert_eq!(deps_for("DeepChain.unresolvedRoot"), "import:foo.*");
    assert_eq!(
        deps_for("DeepChain.unresolvedScopedMethodRef"),
        "call:UnknownOuter.Inner.make\nimport:foo.*"
    );
    assert_eq!(
        deps_for("DeepChain.unresolvedGenericMethodRef"),
        "call:UnknownBox.create\nimport:foo.*"
    );
    for err in [over_field, over_call] {
        assert!(matches!(
            err,
            ClaimLockError::TargetResolution {
                kind: IssueKind::Broken,
                ref detail,
                ..
            } if detail.contains("AST nesting depth exceeds limit")
        ));
    }
}

#[test]
fn test_java_wildcard_type_params_refcount_preserves_shadowed_outer_param_on_pop() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let java_f = dir.path().join("ShadowParams.java");
    fs::write(
        &java_f,
        concat!(
            "package com.example;\n",
            "import com.ext.*;\n",
            "class ShadowOuter<T> {\n",
            "    T before(T x) { return x; }\n",
            "    <T, U> T inner(T x, U y) { return x; }\n",
            "    T after(T x) { return x; }\n",
            "}\n",
            "class LeakCheck<T> {\n",
            "    <U> U inner(U x) { return x; }\n",
            "    void usesUnscopedU(U x) {}\n",
            "}\n",
        ),
    )
    .unwrap();

    // Act
    let shadow_deps = extract_ok(
        &java_f,
        "ShadowParams.java",
        Some("ShadowOuter"),
        SliceKind::Deps,
    );
    let leak_deps = extract_ok(
        &java_f,
        "ShadowParams.java",
        Some("LeakCheck"),
        SliceKind::Deps,
    );

    // Assert
    assert_eq!(shadow_deps.canonical, "");
    assert_eq!(leak_deps.canonical, "import:com.ext.*");
}

#[test]
fn test_java_wildcard_many_type_params_resolves_accurately_and_linearly() {
    // Arrange: 4,000 generic type parameters + wildcard import + methods referencing all 4,000
    // type parameters with and without an unresolved external type.
    const COUNT: usize = 4_000;

    let mut type_params = String::with_capacity(COUNT * 7);
    let mut body_refs = String::with_capacity(COUNT * 24);
    for i in 0..COUNT {
        if i > 0 {
            type_params.push_str(", ");
        }
        write!(type_params, "T{i}").unwrap();
        writeln!(body_refs, "        T{i} v{i} = null;").unwrap();
    }

    let source = format!(
        concat!(
            "package com.example;\n",
            "import com.ext.*;\n",
            "public class ManyTypeParams<{params}> {{\n",
            "    void onlyTypeParams() {{\n",
            "{refs}",
            "    }}\n",
            "    void withExternal() {{\n",
            "{refs}",
            "        ExternalThing ext = null;\n",
            "    }}\n",
            "}}\n",
        ),
        params = type_params,
        refs = body_refs,
    );
    let tree = parse_source(LanguageId::Java, &source).unwrap();
    let parsed = ParsedSource::new(LanguageId::Java, source, tree);

    // Act: time deps extraction itself (separate from tree-sitter C parsing).
    let start_only = Instant::now();
    let only_params = extract_from_tree_cached(
        &parsed,
        Some("ManyTypeParams.onlyTypeParams"),
        SliceKind::Deps,
        "ManyTypeParams.java#ManyTypeParams.onlyTypeParams",
    )
    .unwrap();
    let elapsed_only = start_only.elapsed();

    let start_ext = Instant::now();
    let with_external = extract_from_tree_cached(
        &parsed,
        Some("ManyTypeParams.withExternal"),
        SliceKind::Deps,
        "ManyTypeParams.java#ManyTypeParams.withExternal",
    )
    .unwrap();
    let elapsed_ext = start_ext.elapsed();

    // Assert
    assert_eq!(only_params.canonical, "");
    assert_eq!(with_external.canonical, "import:com.ext.*");
    assert!(
        elapsed_only < Duration::from_secs(1),
        "4,000-param Java wildcard deps (only type params) took {elapsed_only:?} (budget < 1s)"
    );
    assert!(
        elapsed_ext < Duration::from_secs(1),
        "4,000-param Java wildcard deps (with external type) took {elapsed_ext:?} (budget < 1s)"
    );
}

#[test]
fn test_java_wildcard_deps_caches_local_names_across_many_method_queries() {
    // Arrange: Java class with wildcard import and 1,000 methods (local helper + external type)
    let mut src = String::from("package com.example;\nimport com.ext.*;\npublic class Big {\n");
    src.push_str("    static class LocalHelper {}\n");
    for i in 0..1_000 {
        if i == 999 {
            writeln!(src, "    ExternalType m{i}() {{ return null; }}").unwrap();
        } else {
            writeln!(src, "    LocalHelper m{i}() {{ return null; }}").unwrap();
        }
    }
    src.push_str("}\n");
    let tree = parse_source(LanguageId::Java, &src).unwrap();
    let parsed = ParsedSource::new(LanguageId::Java, src, tree);

    // Act: query 500 methods on the same ParsedSource; local_names is built once via OnceLock
    let start = Instant::now();
    for i in 0..499 {
        let sel = format!("Big.m{i}");
        let ev = extract_from_tree_cached(&parsed, Some(&sel), SliceKind::Deps, &sel).unwrap();
        assert_eq!(ev.canonical, "");
    }
    let ext =
        extract_from_tree_cached(&parsed, Some("Big.m999"), SliceKind::Deps, "Big.m999").unwrap();
    let elapsed = start.elapsed();

    // Assert
    assert_eq!(ext.canonical, "import:com.ext.*");
    assert!(
        elapsed < Duration::from_millis(500),
        "500 Java wildcard deps queries across 1,000 methods took too long: {elapsed:?}"
    );
}

#[test]
fn test_java_static_vs_non_static_imports_distinguished_in_whole_file_and_wildcards() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let non_static_wc = dir.path().join("NonStaticWc.java");
    let static_wc = dir.path().join("StaticWc.java");
    let non_static_single = dir.path().join("NonStaticSingle.java");
    let static_single = dir.path().join("StaticSingle.java");
    let lower_static = dir.path().join("LowerStatic.java");
    fs::write(
        &non_static_wc,
        "import com.example.Outer.*;\nclass A { void m() { doWork(); } }\n",
    )
    .unwrap();
    fs::write(
        &static_wc,
        "import static com.example.Outer.*;\nclass A { void m() { doWork(); } }\n",
    )
    .unwrap();
    fs::write(
        &non_static_single,
        "import com.example.Outer.Inner;\nclass A { Inner x; }\n",
    )
    .unwrap();
    fs::write(
        &static_single,
        "import static com.example.Outer.Inner;\nclass A { Inner x; }\n",
    )
    .unwrap();
    fs::write(
        &lower_static,
        "import static com.example.util_helpers.*;\nclass A { void m() { doWork(); } }\n",
    )
    .unwrap();

    // Act
    let file_non_static_wc = extract_ok(&non_static_wc, "NonStaticWc.java", None, SliceKind::Deps);
    let file_static_wc = extract_ok(&static_wc, "StaticWc.java", None, SliceKind::Deps);
    let file_non_static_s = extract_ok(
        &non_static_single,
        "NonStaticSingle.java",
        None,
        SliceKind::Deps,
    );
    let file_static_s = extract_ok(&static_single, "StaticSingle.java", None, SliceKind::Deps);
    let sym_non_static_wc = extract_ok(
        &non_static_wc,
        "NonStaticWc.java",
        Some("A.m"),
        SliceKind::Deps,
    );
    let sym_lower_static = extract_ok(
        &lower_static,
        "LowerStatic.java",
        Some("A.m"),
        SliceKind::Deps,
    );

    // Assert
    assert_ne!(file_non_static_wc.sig, file_static_wc.sig);
    assert_eq!(file_non_static_wc.canonical, "import:com.example.Outer.*");
    assert_eq!(
        file_static_wc.canonical,
        "import:static com.example.Outer.*"
    );
    assert_ne!(file_non_static_s.sig, file_static_s.sig);
    assert_eq!(sym_non_static_wc.canonical, "call:doWork");
    assert_eq!(
        sym_lower_static.canonical,
        "call:doWork\nimport:static com.example.util_helpers.*"
    );
}

#[test]
fn test_java_static_wildcard_retains_lowercase_field_receivers_and_excludes_try_pattern_locals() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let java_f = dir.path().join("Receivers.java");
    fs::write(
        &java_f,
        concat!(
            "import static java.lang.System.*;\n",
            "import static com.example.Config.*;\n",
            "class Receivers {\n",
            "    Object fieldRead() { return out.checkError; }\n",
            "    void chainedCall() { defaultConfig.http.send(); }\n",
            "    int readProp() { return defaultConfig.timeout; }\n",
            "    void writeProp() { defaultConfig.timeout = 5; }\n",
            "    Object pkgQualified() { return java.util.Collections.EMPTY_LIST; }\n",
            "    int tryRes() { try (String r = \"\") { return r.length(); } }\n",
            "    int instPat(Object o) { if (o instanceof String s) { return s.length(); } return 0; }\n",
            "    int switchPat(Object o) { return switch (o) { case String s -> s.length(); default -> 0; }; }\n",
            "}\n",
        ),
    )
    .unwrap();

    // Act & Assert: lowercase static-imported field receivers retain static wildcards
    for sel in [
        "Receivers.fieldRead",
        "Receivers.chainedCall",
        "Receivers.readProp",
        "Receivers.writeProp",
    ] {
        let deps = extract_ok(&java_f, "Receivers.java", Some(sel), SliceKind::Deps).canonical;
        assert!(
            deps.contains("import:static com.example.Config.*"),
            "{sel} should retain static wildcard; got: {deps:?}"
        );
    }
    // Package-qualified static access and try/instanceof/switch pattern locals do not
    for sel in [
        "Receivers.pkgQualified",
        "Receivers.tryRes",
        "Receivers.instPat",
        "Receivers.switchPat",
    ] {
        let deps = extract_ok(&java_f, "Receivers.java", Some(sel), SliceKind::Deps).canonical;
        assert!(
            !deps.contains("import:static com.example.Config.*"),
            "{sel} should not retain static wildcard; got: {deps:?}"
        );
    }
}

#[test]
fn test_java_static_wildcard_retains_uppercase_constants_on_lowercase_receivers() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let java_f = dir.path().join("ConstReceivers.java");
    fs::write(
        &java_f,
        concat!(
            "import static com.example.Defaults.*;\n",
            "class ConstReceivers {\n",
            "    int directConst() { return defaultConfig.MAX_RETRIES; }\n",
            "    int nestedConst() { return defaultConfig.http.MAX_RETRIES; }\n",
            "    String constCall() { return defaultConfig.MAX_RETRIES.toString(); }\n",
            "    Object pkgField() { return java.util.Collections.EMPTY_LIST; }\n",
            "    Object pkgCall() { return java.util.Arrays.asList(1); }\n",
            "    Object pkgRef() { return (java.util.function.Predicate<Object>) java.util.Objects::nonNull; }\n",
            "}\n",
        ),
    )
    .unwrap();

    // Act & Assert
    for sel in [
        "ConstReceivers.directConst",
        "ConstReceivers.nestedConst",
        "ConstReceivers.constCall",
    ] {
        let deps = extract_ok(&java_f, "ConstReceivers.java", Some(sel), SliceKind::Deps).canonical;
        assert!(
            deps.contains("import:static com.example.Defaults.*"),
            "{sel} should retain static wildcard; got: {deps:?}"
        );
    }
    for sel in [
        "ConstReceivers.pkgField",
        "ConstReceivers.pkgCall",
        "ConstReceivers.pkgRef",
    ] {
        let deps = extract_ok(&java_f, "ConstReceivers.java", Some(sel), SliceKind::Deps).canonical;
        assert!(
            !deps.contains("import:static com.example.Defaults.*"),
            "{sel} should not retain static wildcard; got: {deps:?}"
        );
    }
}

#[test]
fn test_java_record_patterns_and_record_components_classify_wildcards_accurately() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let pat_f = dir.path().join("RecPat.java");
    let rec_f = dir.path().join("Point.java");
    fs::write(
        &pat_f,
        concat!(
            "import com.ext.*;\n",
            "import static com.unrelated.Helpers.*;\n",
            "import static pkg.Util.x;\n",
            "record Box(int a, int b) {}\n",
            "class RecPat {\n",
            "    int extPat(Object o) { return (o instanceof ExternalRecord(int a, int b)) ? a + b : 0; }\n",
            "    int nestedPat(Object o) { return (o instanceof OuterRecord(InnerRecord(int a))) ? a : 0; }\n",
            "    int localPat(Object o) { return (o instanceof Box(int x, int z)) ? 1 : 0; }\n",
            "    int varPat(Object o) { return (o instanceof Box(var z1, var z2)) ? z1 + z2 : 0; }\n",
            "}\n",
        ),
    )
    .unwrap();
    fs::write(
        &rec_f,
        concat!(
            "import static com.unrelated.Helpers.*;\n",
            "public record Point(int x, int y) {\n",
            "    public Point { if (x < 0 || y < 0) throw new IllegalArgumentException(); }\n",
            "    public int sum() { return x + y; }\n",
            "}\n",
        ),
    )
    .unwrap();

    // Act & Assert: external record patterns resolve as unresolved types (retaining type wildcards
    // — and static wildcards since JLS §7.5.4 static wildcards can also import nested record types)
    for sel in ["RecPat.extPat", "RecPat.nestedPat"] {
        let deps = extract_ok(&pat_f, "RecPat.java", Some(sel), SliceKind::Deps).canonical;
        assert!(deps.contains("import:com.ext.*"), "{sel} got: {deps:?}");
    }
    // Local record pattern component bindings and record fields retain neither wildcard
    for sel in ["RecPat.localPat", "RecPat.varPat"] {
        let deps = extract_ok(&pat_f, "RecPat.java", Some(sel), SliceKind::Deps).canonical;
        assert_eq!(deps, "", "{sel} should not retain any wildcard");
    }
    assert_eq!(
        extract_ok(&rec_f, "Point.java", Some("Point.sum"), SliceKind::Deps).canonical,
        ""
    );
    assert_eq!(
        extract_ok(&rec_f, "Point.java", Some("Point.Point"), SliceKind::Deps).canonical,
        "call:IllegalArgumentException"
    );
}

#[test]
fn test_java_record_varargs_and_implicit_accessors_do_not_retain_static_wildcards() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let bag_f = dir.path().join("Bag.java");
    let pt_f = dir.path().join("PointAcc.java");
    fs::write(
        &bag_f,
        concat!(
            "import static com.other.Helpers.*;\n",
            "public record Bag(String label, String... items) {\n",
            "    public int count() { return label.length() + items.length; }\n",
            "    public int viaAcc() { return label().length() + items().length; }\n",
            "}\n",
        ),
    )
    .unwrap();
    fs::write(
        &pt_f,
        concat!(
            "import static com.other.Helpers.*;\n",
            "public record PointAcc(int x, int y) {\n",
            "    public int sumField() { return x + y; }\n",
            "    public int sumAccessor() { return x() + y(); }\n",
            "}\n",
        ),
    )
    .unwrap();

    // Act & Assert
    assert_eq!(
        extract_ok(&bag_f, "Bag.java", Some("Bag.count"), SliceKind::Deps).canonical,
        ""
    );
    assert_eq!(
        extract_ok(&bag_f, "Bag.java", Some("Bag.viaAcc"), SliceKind::Deps).canonical,
        "call:items\ncall:label"
    );
    assert_eq!(
        extract_ok(&bag_f, "Bag.java", Some("Bag"), SliceKind::Deps).canonical,
        "call:items\ncall:label"
    );
    assert_eq!(
        extract_ok(
            &pt_f,
            "PointAcc.java",
            Some("PointAcc.sumField"),
            SliceKind::Deps
        )
        .canonical,
        ""
    );
    assert_eq!(
        extract_ok(
            &pt_f,
            "PointAcc.java",
            Some("PointAcc.sumAccessor"),
            SliceKind::Deps
        )
        .canonical,
        "call:x\ncall:y"
    );
    assert_eq!(
        extract_ok(&pt_f, "PointAcc.java", Some("PointAcc"), SliceKind::Deps).canonical,
        "call:x\ncall:y"
    );
}

#[test]
fn test_java_annotations_classify_as_types_not_static_members_for_wildcard_retention() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let java_f = dir.path().join("Annos.java");
    fs::write(
        &java_f,
        concat!(
            "import org.junit.*;\n",
            "import static org.mockito.Mockito.*;\n",
            "import com.pkg.KnownOuter;\n",
            "class Annos {\n",
            "    @Test void marker() {}\n",
            "    @MyAnno(value = 1) void withArgs() {}\n",
            "    void typeUse(java.util.List<@NonNull String> xs) {}\n",
            "    @Outer.InnerAnno void scopedUnresolved() {}\n",
            "    @KnownOuter.InnerAnno void scopedImported() {}\n",
            "    @java.lang.Deprecated void fqJdk() {}\n",
            "    @org.example.MyAnno void fqPkg() {}\n",
            "    @Override public String toString() { return \"\"; }\n",
            "    @java.lang.SuppressWarnings(STATIC_KEY) void staticArg() {}\n",
            "}\n",
        ),
    )
    .unwrap();

    // Act & Assert: unresolved annotations retain type wildcards (`import:org.junit.*`)
    for sel in [
        "Annos.marker",
        "Annos.withArgs",
        "Annos.typeUse",
        "Annos.scopedUnresolved",
    ] {
        let deps = extract_ok(&java_f, "Annos.java", Some(sel), SliceKind::Deps).canonical;
        assert!(
            deps.contains("import:org.junit.*"),
            "{sel} should retain type wildcard; got: {deps:?}"
        );
    }

    // Fully qualified, explicitly imported, and java.lang annotations retain neither wildcard
    for sel in [
        "Annos.scopedImported",
        "Annos.fqJdk",
        "Annos.fqPkg",
        "Annos.toString",
    ] {
        let deps = extract_ok(&java_f, "Annos.java", Some(sel), SliceKind::Deps).canonical;
        assert!(
            !deps.contains("import:org.junit.*") && !deps.contains("import:static org.mockito"),
            "{sel} should retain neither wildcard; got: {deps:?}"
        );
    }

    // Static identifier inside annotation argument value still retains static wildcard only
    let static_arg = extract_ok(
        &java_f,
        "Annos.java",
        Some("Annos.staticArg"),
        SliceKind::Deps,
    );
    assert_eq!(static_arg.canonical, "import:static org.mockito.Mockito.*");
}

#[test]
fn test_java_wildcard_caches_enclosing_record_components_and_type_params_linearly() {
    // Arrange: 1,000-component record + 1,000-type-param class with 1,000 methods each
    const N: usize = 1_000;
    let mut rec_src = String::from("import java.util.*;\npublic record BigRec(");
    for i in 0..N {
        if i > 0 {
            rec_src.push_str(", ");
        }
        write!(rec_src, "int c{i}").unwrap();
    }
    rec_src.push_str(") {\n");
    for i in 0..N {
        writeln!(rec_src, "    int m{i}() {{ return c{i} + c{i}(); }}").unwrap();
    }
    rec_src.push_str("}\n");

    let mut gen_src = String::from("import java.util.*;\npublic class BigGen<");
    for i in 0..N {
        if i > 0 {
            gen_src.push_str(", ");
        }
        write!(gen_src, "T{i}").unwrap();
    }
    gen_src.push_str("> {\n");
    for i in 0..N {
        writeln!(gen_src, "    T{i} m{i}(T{i} x) {{ return x; }}").unwrap();
    }
    gen_src.push_str("}\n");

    let rec_parsed = ParsedSource::new(
        LanguageId::Java,
        rec_src.clone(),
        parse_source(LanguageId::Java, &rec_src).unwrap(),
    );
    let gen_parsed = ParsedSource::new(
        LanguageId::Java,
        gen_src.clone(),
        parse_source(LanguageId::Java, &gen_src).unwrap(),
    );

    // Act
    let start = Instant::now();
    for i in 0..N {
        let r_sel = format!("BigRec.m{i}");
        let r_ev =
            extract_from_tree_cached(&rec_parsed, Some(&r_sel), SliceKind::Deps, &r_sel).unwrap();
        assert_eq!(r_ev.canonical, format!("call:c{i}"));

        let g_sel = format!("BigGen.m{i}");
        let g_ev =
            extract_from_tree_cached(&gen_parsed, Some(&g_sel), SliceKind::Deps, &g_sel).unwrap();
        assert_eq!(g_ev.canonical, "");
    }
    let elapsed = start.elapsed();

    // Assert: O(N + M) cached ancestor lookups complete well under 1.5s
    assert!(
        elapsed < Duration::from_millis(1_500),
        "1,000x1,000 Java wildcard ancestor lookups took too long: {elapsed:?}"
    );
}

#[test]
fn test_java_wildcards_scope_locals_by_enclosing_type_and_java_namespace() {
    // Arrange: unrelated sibling class members and same-class fields must NOT suppress wildcard
    // type or static-method imports in `App.check`.
    let src = concat!(
        "import com.sec.*;\n",
        "import static com.sec.Checks.*;\n",
        "class App {\n",
        "    int Validator;\n",
        "    int verify;\n",
        "    void check() { Validator v = null; verify(); }\n",
        "}\n",
        "class Unrelated {\n",
        "    static class Validator {}\n",
        "    void verify() {}\n",
        "}\n",
    );
    let parsed = ParsedSource::new(
        LanguageId::Java,
        src.to_owned(),
        parse_source(LanguageId::Java, src).unwrap(),
    );

    // Act
    let deps = extract_from_tree_cached(
        &parsed,
        Some("App.check"),
        SliceKind::Deps,
        "App.java#App.check",
    )
    .unwrap();

    // Assert: BOTH wildcard imports are retained
    assert_eq!(
        deps.canonical,
        "call:verify\nimport:com.sec.*\nimport:static com.sec.Checks.*"
    );
}

#[test]
fn test_java_static_wildcards_scope_locals_and_nested_records_lexically() {
    // Arrange (M6): locals in sibling methods, later sibling blocks, and nested records must NOT
    // suppress `import static com.v1.Constants.*;` for earlier/outer references to `SECRET_VAL`.
    let src = concat!(
        "import static com.v1.Constants.*;\n",
        "class Foo {\n",
        "    int get() { return SECRET_VAL; }\n",
        "    void other() { int SECRET_VAL = 1; }\n",
        "    int laterBlock() { int x = SECRET_VAL; { int SECRET_VAL = 1; } return x; }\n",
        "    int afterBlock() { { int SECRET_VAL = 1; } return SECRET_VAL; }\n",
        "    record Inner(int SECRET_VAL) { int own() { return SECRET_VAL; } }\n",
        "    int localShadows() { int SECRET_VAL = 1; return SECRET_VAL; }\n",
        "}\n",
    );
    let parsed = ParsedSource::new(
        LanguageId::Java,
        src.to_owned(),
        parse_source(LanguageId::Java, src).unwrap(),
    );

    // Act & Assert: class, sibling-before-local, and before/after-block methods retain static wildcard
    for sel in ["Foo", "Foo.get", "Foo.laterBlock", "Foo.afterBlock"] {
        let deps = extract_from_tree_cached(&parsed, Some(sel), SliceKind::Deps, sel)
            .unwrap()
            .canonical;
        assert!(
            deps.contains("import:static com.v1.Constants.*"),
            "{sel} must retain static wildcard; got: {deps:?}"
        );
    }
    // Nested record's own component and genuine in-scope local var do NOT retain static wildcard
    for sel in ["Foo.Inner.own", "Foo.localShadows"] {
        let deps = extract_from_tree_cached(&parsed, Some(sel), SliceKind::Deps, sel)
            .unwrap()
            .canonical;
        assert_eq!(deps, "", "{sel} should not retain static wildcard");
    }
}

#[test]
fn test_java_wildcards_track_local_types_and_record_header_members() {
    // Arrange (Pass 36 #14a & #14c)
    let src = concat!(
        "import pkg.*;\n",
        "class A {\n",
        "    void m() {\n",
        "        class LocalHelper {}\n",
        "        LocalHelper h = new LocalHelper();\n",
        "    }\n",
        "    void r() {\n",
        "        record LocalRec(int v) {}\n",
        "        LocalRec lr = new LocalRec(1);\n",
        "    }\n",
        "}\n",
        "record RecHeader(Foo x) {\n",
        "    static class Foo {}\n",
        "}\n",
    );
    let parsed = ParsedSource::new(
        LanguageId::Java,
        src.to_owned(),
        parse_source(LanguageId::Java, src).unwrap(),
    );

    // Act & Assert: none of these should retain unused `import:pkg.*`
    for sel in ["A.m", "A.r", "RecHeader"] {
        let deps = extract_from_tree_cached(&parsed, Some(sel), SliceKind::Deps, sel)
            .unwrap()
            .canonical;
        assert!(
            !deps.contains("import:pkg.*"),
            "{sel} falsely retained wildcard import: {deps:?}"
        );
    }
}

#[test]
fn test_java_wildcards_exclude_resolved_type_calls_and_pop_instanceof_patterns_in_else() {
    // Arrange (Pass 37 #13 & #29 + Pass 48 #21 JLS §6.5.2/§15.13):
    // Ambiguous qualifiers (`List.of()`, `List::of`) can be captured by `import static ...*`,
    // whereas strict type positions (`List.class`, `List::new`, `new ...`, `(List)`) cannot.
    let src = concat!(
        "import java.util.List;\n",
        "import com.unrelated.TypeHelpers.*;\n",
        "import static com.unrelated.Helpers.*;\n",
        "class A {\n",
        "    Object call() { return List.of(); }\n",
        "    Object mref() { return (java.util.function.Supplier<Object>) List::of; }\n",
        "    Class<?> cls() { return List.class; }\n",
        "    Object ctorRef() { return (java.util.function.Supplier<Object>) List::new; }\n",
        "    Object castVal(Object o) { return (List<?>) o; }\n",
        "    int elsePat(Object o) {\n",
        "        if (o instanceof String s) { return s.length(); }\n",
        "        else { return s.length(); }\n",
        "    }\n",
        "}\n",
    );
    let parsed = ParsedSource::new(
        LanguageId::Java,
        src.to_owned(),
        parse_source(LanguageId::Java, src).unwrap(),
    );

    // Act & Assert (#29 / #21): `List` in `List.of()` / `List::of` does NOT retain type wildcard
    // `TypeHelpers.*`, while JLS §6.5.2 / §15.13 retains static wildcard `Helpers.*`; strict
    // type positions retain neither wildcard.
    for sel in ["A.call", "A.mref"] {
        let deps = extract_from_tree_cached(&parsed, Some(sel), SliceKind::Deps, sel)
            .unwrap()
            .canonical;
        assert!(
            !deps.contains("import:com.unrelated.TypeHelpers.*")
                && deps.contains("import:static com.unrelated.Helpers.*"),
            "{sel} unexpected wildcard deps: {deps:?}"
        );
    }
    for sel in ["A.cls", "A.ctorRef", "A.castVal"] {
        let deps = extract_from_tree_cached(&parsed, Some(sel), SliceKind::Deps, sel)
            .unwrap()
            .canonical;
        assert!(
            !deps.contains("import:com.unrelated.TypeHelpers.*")
                && !deps.contains("import:static com.unrelated.Helpers.*"),
            "{sel} falsely retained wildcard: {deps:?}"
        );
    }

    // Act & Assert (#13): `s` in `else` is NOT shadowed by `if` pattern variable -> retains static wildcard
    let else_deps =
        extract_from_tree_cached(&parsed, Some("A.elsePat"), SliceKind::Deps, "A.elsePat")
            .unwrap()
            .canonical;
    assert!(
        else_deps.contains("import:static com.unrelated.Helpers.*"),
        "A.elsePat lost static wildcard due to leaked pattern var: {else_deps:?}"
    );
}

#[test]
fn test_java_pass39_value_shadowed_upper_roots_receiver_param_type_param_mref_and_case_default() {
    // Arrange (Pass 39 #28, #42, #43, #44)
    let src = concat!(
        "import com.ext.*;\n",
        "import static com.swild.Helpers.*;\n",
        "class Outer {\n",
        "    Object Helper;\n",
        "    void fieldCall() { Helper.toString(); }\n",
        "    int fieldAccess() { return Helper.hashCode(); }\n",
        "    void varCall(Object Local) { Local.toString(); }\n",
        "    void patCall(Object o) { if (o instanceof String Pat) { Pat.toString(); } }\n",
        "    void receiverParam(Outer Outer.this) {}\n",
        "    <T extends Runnable> Runnable typeParamRef(T t) { return T::run; }\n",
        "    <T> Class<?> typeParamClass() { return Outer.class; }\n",
        "    <T> java.util.function.Supplier<Outer> ctorRef() { return Outer::new; }\n",
        "    int caseNullDefault(Object o) {\n",
        "        return switch (o) {\n",
        "            case null, default -> 1;\n",
        "        };\n",
        "    }\n",
        "    enum E {\n",
        "        CONST;\n",
        "        String read() { return CONST.toString(); }\n",
        "    }\n",
        "    record R(Object Comp) {\n",
        "        String read() { return Comp.toString(); }\n",
        "        Runnable ref() { return Comp::toString; }\n",
        "    }\n",
        "}\n",
    );
    let parsed = ParsedSource::new(
        LanguageId::Java,
        src.to_owned(),
        parse_source(LanguageId::Java, src).unwrap(),
    );

    // Act & Assert: none of these should retain unused type or static wildcards
    for sel in [
        "Outer.fieldCall",
        "Outer.fieldAccess",
        "Outer.varCall",
        "Outer.patCall",
        "Outer.receiverParam",
        "Outer.typeParamClass",
        "Outer.ctorRef",
        "Outer.caseNullDefault",
        "Outer.E.read",
        "Outer.R.read",
        "Outer.R.ref",
    ] {
        let deps = extract_from_tree_cached(&parsed, Some(sel), SliceKind::Deps, sel)
            .unwrap()
            .canonical;
        assert!(
            !deps.contains("import:com.ext.*")
                && !deps.contains("import:static com.swild.Helpers.*"),
            "{sel} falsely retained wildcard import: {deps:?}"
        );
    }
    // `T::run` resolves `T` as a known type param (no `import:com.ext.*`) while retaining
    // static wildcard per JLS §6.5.2 / §15.13 (`Helpers.T` could shadow `<T>` as expression).
    let tp_ref = extract_from_tree_cached(
        &parsed,
        Some("Outer.typeParamRef"),
        SliceKind::Deps,
        "Outer.typeParamRef",
    )
    .unwrap()
    .canonical;
    assert!(
        !tp_ref.contains("import:com.ext.*")
            && tp_ref.contains("import:static com.swild.Helpers.*"),
        "Outer.typeParamRef got: {tp_ref:?}"
    );
}

#[test]
fn test_java_pass40_wildcard_memleft2_pattern_spine_stays_bounded() {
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

    // Arrange (Pass 40 #3): ensure `java_wildcards.rs` also pushes a single compact pattern event
    // per right child instead of O(L * M) events on a left-leaning `&&` spine.
    const L: usize = 180;
    const M: usize = 128;
    const K: usize = 256;
    let pad = "w".repeat(K);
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
        "import static com.swild.Helpers.*;\nclass WildMem {{\n    boolean run(Object o, boolean f) {{\n        return {expr};\n    }}\n}}\n"
    );
    let parsed = ParsedSource::new(
        LanguageId::Java,
        src.clone(),
        parse_source(LanguageId::Java, &src).unwrap(),
    );

    // Act
    let start = Instant::now();
    let deps = extract_from_tree_cached(&parsed, Some("WildMem.run"), SliceKind::Deps, "run")
        .unwrap()
        .canonical;
    let elapsed = start.elapsed();

    // Assert
    assert!(
        !deps.contains("com.swild.Helpers"),
        "expected v_0 to shadow static wildcard: {deps:?}"
    );
    assert!(
        elapsed < Duration::from_secs(2),
        "wildcard MemLeft2 pattern spine took too long: {elapsed:?}"
    );
}

#[test]
fn test_java_pass42_bare_builtin_names_record_implements_and_non_upper_types() {
    // Arrange (Pass 42 #10, #11, #12)
    let src_builtin = concat!(
        "import static pkg.Kind.*;\n",
        "class BuiltinEnum {\n",
        "    Object retError() { return Error; }\n",
        "    int sw(Object k) { return switch (k) { case String -> 1; default -> 0; }; }\n",
        "}\n",
    );
    let src_rec_impl = concat!(
        "import static pkg.Data.*;\n",
        "import pkg.Ann;\n",
        "import pkg.Iface;\n",
        "record RecImpl(int x) implements @Ann(x) Iface {}\n",
    );
    let src_non_upper = concat!(
        "import pkg.*;\n",
        "class NonUpper {\n",
        "    _Helper h;\n",
        "    $Generated g;\n",
        "    @_MyAnno void anno() {}\n",
        "    void localVar() { var v = 1; }\n",
        "    @org.example.MyAnno void fqPkgAnno() {}\n",
        "}\n",
    );
    let parsed_builtin = ParsedSource::new(
        LanguageId::Java,
        src_builtin.to_owned(),
        parse_source(LanguageId::Java, src_builtin).unwrap(),
    );
    let parsed_rec = ParsedSource::new(
        LanguageId::Java,
        src_rec_impl.to_owned(),
        parse_source(LanguageId::Java, src_rec_impl).unwrap(),
    );
    let parsed_non_upper = ParsedSource::new(
        LanguageId::Java,
        src_non_upper.to_owned(),
        parse_source(LanguageId::Java, src_non_upper).unwrap(),
    );

    // Act & Assert (#10)
    for sel in ["BuiltinEnum.retError", "BuiltinEnum.sw"] {
        let d = extract_from_tree_cached(&parsed_builtin, Some(sel), SliceKind::Deps, sel)
            .unwrap()
            .canonical;
        assert!(d.contains("import:static pkg.Kind.*"), "{sel}: {d:?}");
    }

    // Act & Assert (#11)
    let rec_d = extract_from_tree_cached(&parsed_rec, Some("RecImpl"), SliceKind::Deps, "RecImpl")
        .unwrap()
        .canonical;
    assert!(
        rec_d.contains("import:static pkg.Data.*"),
        "record component x leaked into implements @Ann(x): {rec_d:?}"
    );

    // Act & Assert (#12)
    for sel in ["NonUpper.h", "NonUpper.g", "NonUpper.anno"] {
        let d = extract_from_tree_cached(&parsed_non_upper, Some(sel), SliceKind::Deps, sel)
            .unwrap()
            .canonical;
        assert!(d.contains("import:pkg.*"), "{sel}: {d:?}");
    }
    for sel in ["NonUpper.localVar", "NonUpper.fqPkgAnno"] {
        let d = extract_from_tree_cached(&parsed_non_upper, Some(sel), SliceKind::Deps, sel)
            .unwrap()
            .canonical;
        assert!(
            !deps_contains_pkg_wc(&d),
            "{sel} falsely retained wildcard: {d:?}"
        );
    }
}

fn deps_contains_pkg_wc(deps: &str) -> bool {
    deps.contains("import:pkg.*")
}

#[test]
fn test_java_pass45_non_upper_scoped_type_roots_retain_wildcard() {
    // Arrange (Pass 45 #40): `_`, `$`, and non-cased Unicode scoped type roots must retain
    // `import pkg.*;` while lowercase receivers and local values do not.
    let src = concat!(
        "import pkg.*;\n",
        "class ScopedNonUpper {\n",
        "    _Helper.Inner h;\n",
        "    $Gen.Inner g;\n",
        "    型.Inner u;\n",
        "    void call() { _Helper.work(); }\n",
        "    Object field() { return _Helper.VAL; }\n",
        "    void lower(Object helper) { helper.toString(); }\n",
        "    void localUnder(Object _local) { _local.toString(); }\n",
        "    Object fqPkg() { return java.util.Collections.EMPTY_LIST; }\n",
        "}\n",
    );
    let parsed = ParsedSource::new(
        LanguageId::Java,
        src.to_owned(),
        parse_source(LanguageId::Java, src).unwrap(),
    );

    // Act & Assert
    for sel in [
        "ScopedNonUpper.h",
        "ScopedNonUpper.g",
        "ScopedNonUpper.u",
        "ScopedNonUpper.call",
        "ScopedNonUpper.field",
    ] {
        let d = extract_from_tree_cached(&parsed, Some(sel), SliceKind::Deps, sel)
            .unwrap()
            .canonical;
        assert!(
            deps_contains_pkg_wc(&d),
            "{sel} should retain import:pkg.*; got: {d:?}"
        );
    }
    for sel in [
        "ScopedNonUpper.lower",
        "ScopedNonUpper.localUnder",
        "ScopedNonUpper.fqPkg",
    ] {
        let d = extract_from_tree_cached(&parsed, Some(sel), SliceKind::Deps, sel)
            .unwrap()
            .canonical;
        assert!(
            !deps_contains_pkg_wc(&d),
            "{sel} falsely retained import:pkg.*; got: {d:?}"
        );
    }
}

#[test]
fn test_java_pass48_h21_static_wildcard_ambiguous_qualifiers_jls_6_5_2() {
    // Arrange (#21): JLS §6.5.2 ambiguous qualifiers matching a type import, `java.lang.*`,
    // or type parameter retain `import static ...*`, while value shadows, strict type positions,
    // and non-static wildcards do not.
    let src = concat!(
        "import static com.example.Env.*;\n",
        "import static com.other.Explicit.ExplicitShadow;\n",
        "import com.example.Config;\n",
        "import com.example.TypeWc.*;\n",
        "@Config\n",
        "class Base { int port; void start() {} }\n",
        "class App<T> extends Base {\n",
        "    int viaTypeImportField() { return Config.port; }\n",
        "    void viaTypeImportMethod() { Config.start(); }\n",
        "    int viaChainedTypeImport() { return Config.Sub.port; }\n",
        "    int viaJavaLangBuiltin() { return Error.port; }\n",
        "    int viaTypeParam() { return T.port; }\n",
        "    Runnable viaMethodRef() { return Config::start; }\n",
        "    int viaLocalShadow(int Config) { return Config + 1; }\n",
        "    int viaParamShadow(Base Error) { return Error.port; }\n",
        "    int viaExplicitStatic() { return ExplicitShadow.port; }\n",
        "    Object viaStrictNew() { return new Config(); }\n",
        "    Class<?> viaStrictClass() { return Config.class; }\n",
        "    Object viaStrictCast(Object o) { return (Config) o; }\n",
        "    Object viaStrictCtorRef() { return (java.util.function.Supplier<Config>) Config::new; }\n",
        "    Object viaStrictThis() { return App.this; }\n",
        "    void viaStrictSuper() { App.super.start(); }\n",
        "    Object viaPkgPrefix() { return java.util.Collections.EMPTY_LIST; }\n",
        "}\n",
        "class FieldShadow {\n",
        "    Base Config;\n",
        "    int read() { return Config.port; }\n",
        "}\n",
    );
    let parsed = ParsedSource::new(
        LanguageId::Java,
        src.to_owned(),
        parse_source(LanguageId::Java, src).unwrap(),
    );

    // Act & Assert: ambiguous qualifiers retain static wildcard ONLY (never TypeWc.*)
    for sel in [
        "App.viaTypeImportField",
        "App.viaTypeImportMethod",
        "App.viaChainedTypeImport",
        "App.viaJavaLangBuiltin",
        "App.viaTypeParam",
        "App.viaMethodRef",
    ] {
        let deps = extract_from_tree_cached(&parsed, Some(sel), SliceKind::Deps, sel)
            .unwrap()
            .canonical;
        assert!(
            deps.contains("import:static com.example.Env.*")
                && !deps.contains("import:com.example.TypeWc.*"),
            "{sel} unexpected wildcard deps: {deps:?}"
        );
    }

    // Value shadows, explicit single-static imports, strict type positions, and package prefixes
    // must NOT retain `import:static com.example.Env.*`
    for sel in [
        "App.viaLocalShadow",
        "App.viaParamShadow",
        "App.viaExplicitStatic",
        "App.viaStrictNew",
        "App.viaStrictClass",
        "App.viaStrictCast",
        "App.viaStrictCtorRef",
        "App.viaStrictThis",
        "App.viaStrictSuper",
        "App.viaPkgPrefix",
        "FieldShadow.read",
    ] {
        let deps = extract_from_tree_cached(&parsed, Some(sel), SliceKind::Deps, sel)
            .unwrap()
            .canonical;
        assert!(
            !deps.contains("import:static com.example.Env.*")
                && !deps.contains("import:com.example.TypeWc.*"),
            "{sel} falsely retained wildcard: {deps:?}"
        );
    }
}

#[test]
fn test_java_pass48_h21_non_static_wildcard_file_unaffected() {
    // File with ONLY non-static wildcard (`import com.example.TypeWc.*;`) is completely unaffected
    let type_only_src = concat!(
        "import com.example.TypeWc.*;\n",
        "import com.example.Config;\n",
        "class TypeOnly<T> {\n",
        "    int a() { return Config.port; }\n",
        "    int b() { return Error.port; }\n",
        "    int c() { return T.port; }\n",
        "}\n",
    );
    let parsed_type_only = ParsedSource::new(
        LanguageId::Java,
        type_only_src.to_owned(),
        parse_source(LanguageId::Java, type_only_src).unwrap(),
    );
    assert_eq!(
        extract_from_tree_cached(
            &parsed_type_only,
            Some("TypeOnly"),
            SliceKind::Deps,
            "TypeOnly"
        )
        .unwrap()
        .canonical,
        "import:com.example.Config"
    );
}
