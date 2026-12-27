use std::fmt::Write as _;
use std::time::{Duration, Instant};

use crate::extractors::languages::{LanguageId, parse_source};
use crate::extractors::treesitter::{ParsedSource, extract_from_tree_cached};
use crate::models::SliceKind;

#[test]
fn test_rust_enclosing_mod_scopes_and_shared_attrs_scale_linearly() {
    // Arrange (Pass 38 #1 & #2): 1,000 tiny functions inside `mod big` plus 300 methods sharing a
    // 2,000-arg attribute on `impl S` inside `mod m` must extract in linear cached time.
    let mut big_src = String::from("pub mod big {\n    macro_rules! m0 { () => {}; }\n");
    for i in 0..1_000 {
        writeln!(big_src, "    pub fn f{i}() {{}}").unwrap();
    }
    big_src.push_str("}\n");

    let args = (0..2_000)
        .map(|i| format!("a{i}"))
        .collect::<Vec<_>>()
        .join(", ");
    let mut attr_src =
        format!("pub mod m {{\n    pub struct S;\n    #[my_attr({args})]\n    impl S {{\n");
    for i in 0..300 {
        writeln!(attr_src, "        pub fn m{i}(&self) {{}}").unwrap();
    }
    attr_src.push_str("    }\n}\n");

    let big_parsed = ParsedSource::new(
        LanguageId::Rust,
        big_src.clone(),
        parse_source(LanguageId::Rust, &big_src).unwrap(),
    );
    let attr_parsed = ParsedSource::new(
        LanguageId::Rust,
        attr_src.clone(),
        parse_source(LanguageId::Rust, &attr_src).unwrap(),
    );

    // Act
    let start = Instant::now();
    for i in 0..1_000 {
        let sel = format!("big.f{i}");
        let ev = extract_from_tree_cached(&big_parsed, Some(&sel), SliceKind::Deps, &sel).unwrap();
        assert_eq!(ev.canonical, "");
    }
    for i in 0..300 {
        let sel = format!("m.S.m{i}");
        let ev = extract_from_tree_cached(&attr_parsed, Some(&sel), SliceKind::Deps, &sel).unwrap();
        assert_eq!(ev.canonical, "");
    }
    let elapsed = start.elapsed();

    // Assert
    assert!(
        elapsed < Duration::from_secs(3),
        "cached Rust mod/prefix deps extraction took too long: {elapsed:?}"
    );
}

#[test]
fn test_rust_pass42_turbofish_scoped_path_resolves_base_in_type_namespace_only() {
    // Arrange (Pass 42 #27): `super::Foo::<i32>::new(1)` must NOT resolve inner `super::Foo`
    // in `RustNs::Value` (which would falsely match `use ext_val::Foo;` when `struct Foo<T>` is local).
    let src = concat!(
        "pub struct Foo<T> { pub x: T }\n",
        "impl<T> Foo<T> { pub fn new(x: T) -> Self { Self { x } } }\n",
        "use ext_val::Foo;\n",
        "use ext_ty::Bar;\n",
        "pub mod inner {\n",
        "    pub fn run_local() -> super::Foo<i32> { super::Foo::<i32>::new(1) }\n",
        "    pub fn run_imported() { let _ = super::Bar::<i32>::new(1); }\n",
        "}\n",
    );
    let parsed = ParsedSource::new(
        LanguageId::Rust,
        src.to_owned(),
        parse_source(LanguageId::Rust, src).unwrap(),
    );

    // Act
    let local_deps =
        extract_from_tree_cached(&parsed, Some("inner.run_local"), SliceKind::Deps, "local")
            .unwrap()
            .canonical;
    let imported_deps = extract_from_tree_cached(
        &parsed,
        Some("inner.run_imported"),
        SliceKind::Deps,
        "imported",
    )
    .unwrap()
    .canonical;

    // Assert
    assert_eq!(local_deps, "call:super::Foo::new");
    assert_eq!(
        imported_deps,
        "call:ext_ty::Bar::new\nimport:ext_ty::Bar::new"
    );
}

#[test]
fn test_rust_pass48_impl_outer_attrs_evaluate_outside_impl_generic_params() {
    // Arrange (#25): outer attributes on `impl<T>` / `impl<const TITLE: usize>` / `fn<T>` sit
    // outside those items' generic params, while a method's own attribute stays inside `impl<T>`.
    let src = concat!(
        "use crate::types::T;\n",
        "use crate::docs::TITLE;\n",
        "use pm::{my_attr, make_doc};\n",
        "pub struct Bar<X>(X);\n",
        "#[my_attr(T { x: 1 })]\n",
        "impl<T> Bar<T> {\n",
        "    pub fn m_braced_type() {}\n",
        "}\n",
        "pub struct InnerOnly<X>(X);\n",
        "impl<T> InnerOnly<T> {\n",
        "    #[my_attr(T { x: 1 })]\n",
        "    pub fn inner_attr() {}\n",
        "}\n",
        "pub struct Baz<const N: usize>;\n",
        "#[doc = make_doc!(TITLE)]\n",
        "impl<const TITLE: usize> Baz<TITLE> {\n",
        "    pub fn m_doc_const() {}\n",
        "}\n",
        "pub struct InnerBaz<const N: usize>;\n",
        "impl<const TITLE: usize> InnerBaz<TITLE> {\n",
        "    #[doc = TITLE]\n",
        "    pub fn inner_doc() {}\n",
        "}\n",
        "pub struct BazDirect<const N: usize>;\n",
        "#[doc = TITLE]\n",
        "impl<const TITLE: usize> BazDirect<TITLE> {\n",
        "    pub fn outer_doc() {}\n",
        "}\n",
        "#[my_attr(T { x: 1 })]\n",
        "pub fn outer_fn<T>() {}\n",
    );
    let parsed = ParsedSource::new(
        LanguageId::Rust,
        src.to_owned(),
        parse_source(LanguageId::Rust, src).unwrap(),
    );
    let deps = |sel: &str| {
        extract_from_tree_cached(&parsed, Some(sel), SliceKind::Deps, sel)
            .unwrap()
            .canonical
    };

    // Act & Assert
    assert_eq!(
        deps("Bar.m_braced_type"),
        "import:crate::types::T\nimport:pm::my_attr"
    );
    assert_eq!(deps("InnerOnly.inner_attr"), "import:pm::my_attr");
    assert_eq!(
        deps("Baz.m_doc_const"),
        "call:pm::make_doc!\nimport:crate::docs::TITLE\nimport:pm::make_doc"
    );
    assert_eq!(deps("BazDirect.outer_doc"), "import:crate::docs::TITLE");
    assert_eq!(deps("InnerBaz.inner_doc"), "");
    assert_eq!(
        deps("outer_fn"),
        "import:crate::types::T\nimport:pm::my_attr"
    );
}
