use std::fmt::Write as _;
use std::fs;
use std::time::{Duration, Instant};

use tempfile::TempDir;

use super::super::{
    LanguageId, MAX_IMPORT_EXPANSIONS, build_cached_symbol_index, extract_imports, parse_source,
};
use crate::errors::ClaimLockError;
use crate::extractors::ExtractorRegistry;
use crate::models::{IssueKind, SliceKind};

#[test]
fn test_java_indexes_record_compact_constructor_and_static_imports() {
    // Arrange
    let src = concat!(
        "import static java.util.Objects.requireNonNull;\n",
        "import java.time.*;\n",
        "public record Money(int cents, String currency) {\n",
        "    public Money {\n",
        "        requireNonNull(currency);\n",
        "    }\n",
        "}\n",
    );
    let tree = parse_source(LanguageId::Java, src).unwrap();

    // Act
    let symbols = build_cached_symbol_index(LanguageId::Java, tree.root_node(), src.as_bytes());
    let (map, all) = extract_imports(LanguageId::Java, tree.root_node(), src.as_bytes());

    // Assert
    assert!(symbols.contains_key("Money"));
    assert!(symbols.contains_key("Money.Money"));
    assert_eq!(
        map.get("requireNonNull").map(String::as_str),
        Some("static java.util.Objects.requireNonNull")
    );
    assert!(all.contains("java.time.*"));
}

#[test]
fn test_java_caps_deep_nested_classes_without_stack_overflow() {
    // Arrange
    let src = format!("{}int x = 1;{}", "class A { ".repeat(120), " }".repeat(120));
    let tree = parse_source(LanguageId::Java, &src).unwrap();

    // Act
    let symbols = build_cached_symbol_index(LanguageId::Java, tree.root_node(), src.as_bytes());

    // Assert
    assert!(symbols.contains_key("A"));
    assert!(symbols.len() <= super::MAX_SYMBOL_NESTING_DEPTH + 2);
}

#[test]
fn test_java_deeply_nested_annotated_generic_and_array_types_do_not_overflow() {
    // Arrange: deeply nested `@A` annotations, chained scoped generic types (`A<X>.A<X>...`),
    // and deeply annotated array dimensions all exercise `simplify_java_type`.
    let deep_annotated = format!(
        "class DeepAnno {{ void f({}int x) {{}} }}",
        "@A ".repeat(2000)
    );
    let deep_scoped_generic = format!(
        "class DeepGen {{ void f({}Leaf<X> x) {{}} }}",
        "Outer<X>.".repeat(600)
    );
    let deep_array = format!(
        "class DeepArr {{ void f(int{} x) {{}} }}",
        " @A []".repeat(600)
    );

    let anno_tree = parse_source(LanguageId::Java, &deep_annotated).unwrap();
    let gen_tree = parse_source(LanguageId::Java, &deep_scoped_generic).unwrap();
    let arr_tree = parse_source(LanguageId::Java, &deep_array).unwrap();

    // Act
    let anno_syms = build_cached_symbol_index(
        LanguageId::Java,
        anno_tree.root_node(),
        deep_annotated.as_bytes(),
    );
    let gen_syms = build_cached_symbol_index(
        LanguageId::Java,
        gen_tree.root_node(),
        deep_scoped_generic.as_bytes(),
    );
    let arr_syms = build_cached_symbol_index(
        LanguageId::Java,
        arr_tree.root_node(),
        deep_array.as_bytes(),
    );

    // Assert
    assert!(anno_syms.contains_key("DeepAnno.f(int)"));
    assert!(gen_syms.contains_key("DeepGen.f(Leaf)"));
    assert!(gen_syms.contains_key(&format!("DeepGen.f({}Leaf)", "Outer.".repeat(600))));
    assert!(arr_syms.contains_key(&format!("DeepArr.f(int{})", "[]".repeat(600))));
}

#[test]
fn test_java_simplify_type_preserves_normal_generic_scoped_annotated_and_array_overloads() {
    // Arrange
    let src = concat!(
        "class Api {\n",
        "    void m(@NonNull java.util.List<String> a, Outer<A>.Inner<B>[] b, int c[][]) {}\n",
        "}\n",
    );
    let tree = parse_source(LanguageId::Java, src).unwrap();

    // Act
    let symbols = build_cached_symbol_index(LanguageId::Java, tree.root_node(), src.as_bytes());

    // Assert
    assert!(symbols.contains_key("Api.m(List,Inner[],int[][])"));
    assert!(symbols.contains_key("Api.m(java.util.List,Outer.Inner[],int[][])"));
}

#[test]
fn test_java_overload_disambiguation_and_exists() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let java_f = dir.path().join("Gson.java");
    fs::write(
        &java_f,
        concat!(
            "package com.google.gson;\n",
            "public final class Gson {\n",
            "    public <T> T fromJson(String json, Class<T> classOfT) { return null; }\n",
            "    public <T> T fromJson(java.io.Reader json, java.lang.reflect.Type typeOfT) { return null; }\n",
            "    public <T> T fromJson(JsonElement json, TypeToken<T> typeOfT) { return null; }\n",
            "    public void log(String fmt, Object... args) {}\n",
            "    public void log(String fmt, int[] ids) {}\n",
            "}\n",
        ),
    )
    .unwrap();
    let mut reg = ExtractorRegistry::new();
    let mut get = |sel: &str, slice: SliceKind| {
        reg.extract(dir.path(), "Gson.java", Some(sel), slice)
            .unwrap()
    };

    // Act
    let exists_ov = get("Gson.fromJson", SliceKind::Exists);
    let reader_a = get("Gson.fromJson(Reader, Type)", SliceKind::Signature);
    let reader_b = get(
        "Gson.fromJson(java.io.Reader, java.lang.reflect.Type)",
        SliceKind::Signature,
    );
    let tok_sig = get(
        "Gson.fromJson(JsonElement, TypeToken<T>)",
        SliceKind::Signature,
    );
    let str_sig = get("Gson.fromJson(String, Class)", SliceKind::Signature);
    let varargs = get("Gson.log(String, Object...)", SliceKind::Signature);
    let array = get("Gson.log(String, int[])", SliceKind::Signature);
    let ambig_sig = reg.extract(
        dir.path(),
        "Gson.java",
        Some("Gson.fromJson"),
        SliceKind::Signature,
    );

    // Assert
    assert_eq!(exists_ov.canonical, "exists");
    assert!(matches!(
        ambig_sig,
        Err(ClaimLockError::TargetResolution {
            kind: IssueKind::AmbiguousTarget,
            ..
        })
    ));
    assert_eq!(reader_a.sig, reader_b.sig);
    assert_ne!(tok_sig.sig, str_sig.sig);
    assert_ne!(varargs.sig, array.sig);
}

#[test]
fn test_java_field_method_collision_and_constructors() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let java_f = dir.path().join("Gson.java");
    fs::write(
        &java_f,
        concat!(
            "package com.google.gson;\n",
            "public final class Gson {\n",
            "    private final Excluder excluder = Excluder.DEFAULT;\n",
            "    public Gson() {}\n",
            "    Gson(Excluder excluder) {}\n",
            "    public Excluder excluder() { return excluder; }\n",
            "}\n",
        ),
    )
    .unwrap();
    let mut reg = ExtractorRegistry::new();

    // Act
    let excl_ambig = reg.extract(
        dir.path(),
        "Gson.java",
        Some("Gson.excluder"),
        SliceKind::Signature,
    );
    let excl_method = reg
        .extract(
            dir.path(),
            "Gson.java",
            Some("Gson.excluder()"),
            SliceKind::Signature,
        )
        .unwrap();
    let ctor0 = reg
        .extract(
            dir.path(),
            "Gson.java",
            Some("Gson.Gson()"),
            SliceKind::Signature,
        )
        .unwrap();
    let ctor1 = reg
        .extract(
            dir.path(),
            "Gson.java",
            Some("Gson.Gson(Excluder)"),
            SliceKind::Signature,
        )
        .unwrap();

    // Assert
    assert!(matches!(
        excl_ambig,
        Err(ClaimLockError::TargetResolution {
            kind: IssueKind::AmbiguousTarget,
            ..
        })
    ));
    assert!(
        excl_method
            .snapshot
            .as_deref()
            .unwrap()
            .contains("excluder()")
    );
    assert_ne!(ctor0.sig, ctor1.sig);
}

#[test]
fn test_java_annotation_interface_and_module_indexing() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let anno_f = dir.path().join("SerializedName.java");
    let mod_f = dir.path().join("module-info.java");
    fs::write(
        &anno_f,
        concat!(
            "package com.google.gson.annotations;\n",
            "public @interface SerializedName {\n",
            "    String value();\n",
            "    String[] alternate() default {};\n",
            "}\n",
        ),
    )
    .unwrap();
    fs::write(
        &mod_f,
        "module com.google.gson {\n    exports com.google.gson;\n}\n",
    )
    .unwrap();
    let mut reg = ExtractorRegistry::new();

    // Act
    let anno_exists = reg
        .extract(
            dir.path(),
            "SerializedName.java",
            Some("SerializedName"),
            SliceKind::Exists,
        )
        .unwrap();
    let anno_val_sig = reg
        .extract(
            dir.path(),
            "SerializedName.java",
            Some("SerializedName.value()"),
            SliceKind::Signature,
        )
        .unwrap();
    let anno_alt_val = reg
        .extract(
            dir.path(),
            "SerializedName.java",
            Some("SerializedName.alternate"),
            SliceKind::Value,
        )
        .unwrap();
    let mod_sig = reg
        .extract(
            dir.path(),
            "module-info.java",
            Some("com.google.gson"),
            SliceKind::Signature,
        )
        .unwrap();

    // Assert
    assert_eq!(anno_exists.canonical, "exists");
    assert!(
        anno_val_sig
            .snapshot
            .as_deref()
            .unwrap()
            .contains("value()")
    );
    assert_eq!(anno_alt_val.snapshot.as_deref(), Some("{}"));
    assert!(
        mod_sig
            .snapshot
            .as_deref()
            .unwrap()
            .contains("module com.google.gson")
    );
}

#[test]
fn test_java_large_class_with_many_overloaded_methods_indexes_linearly() {
    // Arrange
    let class_name = format!("C{}", "a".repeat(100_000));
    let mut src = format!("class {class_name} {{\n");
    for i in 0..800 {
        writeln!(src, "    void m(p.T{i} x) {{}}").unwrap();
    }
    src.push_str("}\n");
    let tree = parse_source(LanguageId::Java, &src).unwrap();

    // Act
    let started = Instant::now();
    let symbols = build_cached_symbol_index(LanguageId::Java, tree.root_node(), src.as_bytes());
    let elapsed = started.elapsed();

    // Assert
    assert!(
        elapsed < Duration::from_secs(2),
        "indexing 100 KB class with 800 overloads took {elapsed:?}"
    );
    assert_eq!(
        symbols.get(&format!("{class_name}.m")).map(<[_]>::len),
        Some(800)
    );
    assert!(symbols.contains_key(&format!("{class_name}.m(T0)")));
    assert!(symbols.contains_key(&format!("{class_name}.m(p.T0)")));
    assert!(symbols.contains_key(&format!("{class_name}.m(T799)")));
    assert!(symbols.contains_key(&format!("{class_name}.m(p.T799)")));
    let total_key_bytes: usize = symbols.keys().map(str::len).sum();
    assert!(
        total_key_bytes < 150_000,
        "expected O(N) trie key storage without prefix amplification, got {total_key_bytes} bytes"
    );
}

#[test]
fn test_java_record_with_many_params_and_compact_constructors_precomputes_params_once() {
    // Arrange
    let mut src = String::from("public record Big(java.util.List<String> p0");
    for i in 1..2_000 {
        write!(src, ", int p{i}").unwrap();
    }
    src.push_str(") {\n");
    for _ in 0..1_000 {
        src.push_str("    public Big {}\n");
    }
    src.push_str("}\n");
    let tree = parse_source(LanguageId::Java, &src).unwrap();

    let mut simple_params = String::from("List");
    let mut qual_params = String::from("java.util.List");
    for _ in 1..2_000 {
        simple_params.push_str(",int");
        qual_params.push_str(",int");
    }
    let simple_sel = format!("Big.Big({simple_params})");
    let qual_sel = format!("Big.Big({qual_params})");

    // Act
    let started = Instant::now();
    let symbols = build_cached_symbol_index(LanguageId::Java, tree.root_node(), src.as_bytes());
    let elapsed = started.elapsed();

    // Assert
    assert!(
        elapsed < Duration::from_millis(500),
        "indexing record with 2,000 params and 1,000 compact ctors took {elapsed:?}"
    );
    assert_eq!(symbols.get("Big.Big").map(<[_]>::len), Some(1_000));
    assert_eq!(symbols.get(&simple_sel).map(<[_]>::len), Some(1_000));
    assert_eq!(symbols.get(&qual_sel).map(<[_]>::len), Some(1_000));
}

#[test]
fn test_java_record_distinct_invalid_compact_constructors_stay_linear_memory() {
    // Arrange: record with large param signature + 1,000 distinct invalid compact ctors + nested record
    let brackets = "[]".repeat(15_000);
    let mut src = format!("public record Outer(pkg.Type{brackets} a) {{\n");
    src.push_str("    public Outer {}\n");
    for i in 0..1_000 {
        writeln!(src, "    c{i} {{}}").unwrap();
    }
    src.push_str("    public record Inner(int x) { public Inner {} }\n");
    src.push_str("}\n");
    let tree = parse_source(LanguageId::Java, &src).unwrap();

    // Act
    let started = Instant::now();
    let symbols = build_cached_symbol_index(LanguageId::Java, tree.root_node(), src.as_bytes());
    let elapsed = started.elapsed();

    // Assert: O(|file|) memory and fast indexing (no O(N^2) overload key amplification)
    assert!(
        elapsed < Duration::from_millis(500),
        "indexing record with 1,000 distinct invalid ctors took {elapsed:?}"
    );
    let total_key_bytes: usize = symbols.keys().map(str::len).sum();
    assert!(
        total_key_bytes < 200_000,
        "expected O(N) symbol key bytes, got {total_key_bytes} bytes"
    );
    let valid_simple = format!("Outer.Outer(Type{brackets})");
    let valid_qual = format!("Outer.Outer(pkg.Type{brackets})");
    let invalid_overload = format!("Outer.c0(Type{brackets})");
    assert_eq!(symbols.get("Outer.Outer").map(<[_]>::len), Some(1));
    assert_eq!(symbols.get(&valid_simple).map(<[_]>::len), Some(1));
    assert_eq!(symbols.get(&valid_qual).map(<[_]>::len), Some(1));
    assert_eq!(symbols.get("Outer.c0").map(<[_]>::len), Some(1));
    assert!(symbols.get(&invalid_overload).is_none());
    assert_eq!(
        symbols.get("Outer.Inner.Inner(int)").map(<[_]>::len),
        Some(1)
    );
}

#[test]
fn test_java_imports_enforce_shared_expansion_budget() {
    // Arrange
    let mut src = String::new();
    for i in 0..(MAX_IMPORT_EXPANSIONS + 200) {
        writeln!(src, "import pkg.T{i};").unwrap();
    }
    let tree = parse_source(LanguageId::Java, &src).unwrap();

    // Act
    let (map, all) = extract_imports(LanguageId::Java, tree.root_node(), src.as_bytes());

    // Assert
    assert_eq!(all.len(), MAX_IMPORT_EXPANSIONS);
    assert_eq!(map.len(), MAX_IMPORT_EXPANSIONS);
}

#[test]
fn test_java_overload_indexing_ignores_annotations_and_comments_in_dimensions_and_scoped_types() {
    // Arrange: type-use annotations with `[a-z]` regexes, bracket comments, and qualified scoped types
    let src = concat!(
        "public class Foo {\n",
        "    public void f1(String @Pattern(regexp = \"[a-z]+\") [] xs) {}\n",
        "    public void f1(String[][] xs) {}\n",
        "    public void f2(String [ /* [x] */ ] xs) {}\n",
        "    public void f3(String @Pattern(regexp = \"[a-z]+\") []... xs) {}\n",
        "    public void f4(String xs @Pattern(regexp = \"[a-z]+\") []) {}\n",
        "    public void f5(Outer1.@NonNull Inner x) {}\n",
        "    public void f5(Outer2.Inner x) {}\n",
        "    public void f6(java.util./* doc */ Date d) {}\n",
        "    public void f6(java.sql.Date d) {}\n",
        "    public void f7(java.util.@NonNull List<String> x) {}\n",
        "    public void f7(com.example.List<String> x) {}\n",
        "    public void f8(@NonNull /* doc */ Bar x) {}\n",
        "}\n",
    );
    let tree = parse_source(LanguageId::Java, src).unwrap();

    // Act
    let symbols = build_cached_symbol_index(LanguageId::Java, tree.root_node(), src.as_bytes());

    // Assert: each dimension and qualified overload resolves cleanly without collision or corruption
    assert_eq!(symbols.get("Foo.f1(String[])").map(<[_]>::len), Some(1));
    assert_eq!(symbols.get("Foo.f1(String[][])").map(<[_]>::len), Some(1));
    assert_eq!(symbols.get("Foo.f2(String[])").map(<[_]>::len), Some(1));
    assert_eq!(symbols.get("Foo.f3(String[]...)").map(<[_]>::len), Some(1));
    assert_eq!(symbols.get("Foo.f4(String[])").map(<[_]>::len), Some(1));
    assert_eq!(symbols.get("Foo.f5(Outer1.Inner)").map(<[_]>::len), Some(1));
    assert_eq!(symbols.get("Foo.f5(Outer2.Inner)").map(<[_]>::len), Some(1));
    assert_eq!(
        symbols.get("Foo.f6(java.util.Date)").map(<[_]>::len),
        Some(1)
    );
    assert_eq!(
        symbols.get("Foo.f6(java.sql.Date)").map(<[_]>::len),
        Some(1)
    );
    assert_eq!(
        symbols.get("Foo.f7(java.util.List)").map(<[_]>::len),
        Some(1)
    );
    assert_eq!(
        symbols.get("Foo.f7(com.example.List)").map(<[_]>::len),
        Some(1)
    );
    assert_eq!(symbols.get("Foo.f8(Bar)").map(<[_]>::len), Some(1));
}

#[test]
fn test_java_extract_imports_strips_inline_and_trailing_comments() {
    // Arrange
    let src = concat!(
        "import java.util.List /* trailing */;\n",
        "import java.util./* mid */Map;\n",
        "import static /* st */ java.util.Collections.* /* wc */;\n",
        "import java.io.* /* wild */;\n",
    );
    let tree = parse_source(LanguageId::Java, src).unwrap();

    // Act
    let (map, all) = extract_imports(LanguageId::Java, tree.root_node(), src.as_bytes());

    // Assert
    assert_eq!(map.get("List").map(String::as_str), Some("java.util.List"));
    assert_eq!(map.get("Map").map(String::as_str), Some("java.util.Map"));
    assert!(!map.contains_key("*"));
    assert!(all.contains("java.util.List"));
    assert!(all.contains("java.util.Map"));
    assert!(all.contains("static java.util.Collections.*"));
    assert!(all.contains("java.io.*"));
    assert!(!all.iter().any(|imp| imp.contains("/*")));
}

#[test]
fn test_java_deep_scoped_import_and_package_mark_budget_exhausted() {
    use crate::errors::ClaimLockError;
    use crate::extractors::languages::extract_imports_checked;
    use crate::extractors::treesitter::{ParsedSource, extract_from_tree_cached};
    use crate::models::{IssueKind, SliceKind};

    // Arrange: 260-segment Java import and 260-segment Java package declaration (> MAX_AST_DEPTH)
    let deep_prefix = vec!["p"; 260].join(".");
    let import_src =
        format!("import {deep_prefix}.Good;\nclass App {{ void f() {{ Good.run(); }} }}\n");
    let pkg_src = format!("package {deep_prefix};\nclass App {{ void f(Foo x) {{}} }}\n");

    let imp_tree = parse_source(LanguageId::Java, &import_src).unwrap();
    let pkg_tree = parse_source(LanguageId::Java, &pkg_src).unwrap();

    // Act
    let (_, _, imp_exhausted) = extract_imports_checked(
        LanguageId::Java,
        imp_tree.root_node(),
        import_src.as_bytes(),
    );
    let imp_parsed = ParsedSource::new(LanguageId::Java, import_src, imp_tree);
    let imp_file_err =
        extract_from_tree_cached(&imp_parsed, None, SliceKind::Deps, "App.java").unwrap_err();
    let imp_sym_err = extract_from_tree_cached(
        &imp_parsed,
        Some("App.f"),
        SliceKind::Deps,
        "App.java#App.f",
    )
    .unwrap_err();

    let pkg_parsed = ParsedSource::new(LanguageId::Java, pkg_src, pkg_tree);
    let pkg_overload_err = extract_from_tree_cached(
        &pkg_parsed,
        Some("App.f(com.other.Foo)"),
        SliceKind::Signature,
        "App.java#App.f(com.other.Foo)",
    )
    .unwrap_err();

    // Assert: both deep import and deep package fail closed
    assert!(imp_exhausted);
    for err in [imp_file_err, imp_sym_err, pkg_overload_err] {
        assert!(
            matches!(
                err,
                ClaimLockError::TargetResolution {
                    kind: IssueKind::Broken,
                    ref detail,
                    ..
                } if detail.contains("budget")
            ),
            "expected budget Broken error, got {err:?}"
        );
    }
}

#[test]
fn test_java_pass43_jep512_compact_source_top_level_fields_indexed() {
    use crate::extractors::ExtractorRegistry;
    use crate::models::SliceKind;

    // Arrange (Pass 43 #20): JEP 512 compact source top-level fields are parsed by
    // tree-sitter-java as `local_variable_declaration` directly under `program`.
    let dir = TempDir::new().unwrap();
    let src_v1 = concat!(
        "import static pkg.Helper.compute;\n",
        "int secret = compute(42);\n",
        "void main() {\n",
        "    int local = 1;\n",
        "    System.out.println(secret + local);\n",
        "}\n",
    );
    let src_v2 = concat!(
        "import static pkg.Helper.compute;\n",
        "int secret = compute(99);\n",
        "void main() {\n",
        "    int local = 1;\n",
        "    System.out.println(secret + local);\n",
        "}\n",
    );
    let path = dir.path().join("Compact.java");
    fs::write(&path, src_v1).unwrap();
    let mut reg = ExtractorRegistry::new();

    let get = |r: &mut ExtractorRegistry, sel: &str, slice: SliceKind| {
        r.extract(dir.path(), "Compact.java", Some(sel), slice)
            .unwrap()
    };

    // Act
    let exists = get(&mut reg, "secret", SliceKind::Exists);
    let value_v1 = get(&mut reg, "secret", SliceKind::Value);
    let body_v1 = get(&mut reg, "secret", SliceKind::Body);
    let sig_v1 = get(&mut reg, "secret", SliceKind::Signature);
    let deps_v1 = get(&mut reg, "secret", SliceKind::Deps);
    let local_err = reg.extract(dir.path(), "Compact.java", Some("local"), SliceKind::Exists);

    fs::write(&path, src_v2).unwrap();
    let mut reg2 = ExtractorRegistry::new();
    let value_v2 = get(&mut reg2, "secret", SliceKind::Value);
    let body_v2 = get(&mut reg2, "secret", SliceKind::Body);
    let sig_v2 = get(&mut reg2, "secret", SliceKind::Signature);

    // Assert
    assert_eq!(exists.canonical, "exists");
    assert_eq!(value_v1.snapshot.as_deref(), Some("compute(42)"));
    assert_eq!(value_v2.snapshot.as_deref(), Some("compute(99)"));
    assert_ne!(value_v1.sig, value_v2.sig);
    assert_ne!(body_v1.sig, body_v2.sig);
    assert_eq!(sig_v1.sig, sig_v2.sig);
    assert!(
        !sig_v1.snapshot.as_deref().unwrap_or("").contains("42"),
        "signature leaked field initializer: {:?}",
        sig_v1.snapshot
    );
    assert!(
        deps_v1.canonical.contains("pkg.Helper.compute"),
        "unexpected deps: {}",
        deps_v1.canonical
    );
    assert!(local_err.is_err(), "method-local var must not be indexed");
}
