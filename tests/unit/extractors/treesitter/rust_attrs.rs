use crate::extractors::languages::{LanguageId, parse_source};
use crate::extractors::treesitter::{ParsedSource, extract_from_tree_cached};
use crate::models::SliceKind;

fn extract_rust_deps(src: &str, sel: &str) -> String {
    let parsed = ParsedSource::new(
        LanguageId::Rust,
        src.to_owned(),
        parse_source(LanguageId::Rust, src).unwrap(),
    );
    extract_from_tree_cached(&parsed, Some(sel), SliceKind::Deps, sel)
        .unwrap()
        .canonical
}

#[test]
fn test_rust_builtin_attributes_and_metadata_args_do_not_emit_false_imports_or_globs() {
    // Arrange (#14)
    let src = concat!(
        "use ext::*;\n",
        "use named::{inline, allow, dead_code, cfg, feature, repr, C, derive, cfg_attr, unused};\n",
        "#[inline]\n",
        "#[inline(always)]\n",
        "#[allow(dead_code, unused_variables)]\n",
        "#[cfg(feature = \"x\")]\n",
        "#[cfg_attr(feature = \"x\", allow(dead_code))]\n",
        "pub fn annotated_fn() -> i32 { 1 }\n",
        "#[repr(C)]\n",
        "#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]\n",
        "pub struct AnnotatedStruct { pub a: u8 }\n",
        "pub mod inner {\n",
        "    #![allow(unused)]\n",
        "    #[diagnostic::on_unimplemented(message = \"nope\")]\n",
        "    pub trait Tr {}\n",
        "}\n",
    );

    // Act & Assert
    assert_eq!(extract_rust_deps(src, "annotated_fn"), "");
    assert_eq!(extract_rust_deps(src, "AnnotatedStruct"), "");
    assert_eq!(extract_rust_deps(src, "inner"), "");
    assert_eq!(extract_rust_deps(src, "inner.Tr"), "");
}

#[test]
fn test_rust_derive_traits_cfg_attr_and_custom_proc_macro_attributes_resolve_in_macro_ns() {
    // Arrange (#14)
    let src = concat!(
        "use serde::Serialize as MyDerive;\n",
        "use custom_pkg::{custom_attr, my_macro, foo};\n",
        "use glob_pkg::*;\n",
        "fn my_macro() {}\n",
        "fn custom_attr() {}\n",
        "struct MyDerive {}\n",
        "#[derive(Debug, MyDerive)]\n",
        "pub struct S1 { pub x: i32 }\n",
        "#[derive(Debug, UnknownDerive)]\n",
        "pub struct S2 { pub x: i32 }\n",
        "#[my_macro(foo)]\n",
        "pub fn with_proc_macro() {}\n",
        "#[cfg_attr(feature = \"x\", custom_attr)]\n",
        "pub fn with_cfg_attr() {}\n",
        "#[cfg_attr(feature = \"x\", derive(Debug, MyDerive))]\n",
        "pub struct S3 { pub x: i32 }\n",
        "use my_serde as serde_alias;\n",
        "#[derive(Debug, serde_alias::Serialize)]\n",
        "pub struct S4 { pub x: i32 }\n",
        "#[cfg_attr(feature = \"x\", serde_alias::custom_macro)]\n",
        "pub fn with_scoped_cfg_attr() {}\n",
        "#[doc = my_macro!()]\n",
        "pub fn with_doc_macro() {}\n",
    );

    // Act & Assert
    assert_eq!(extract_rust_deps(src, "S1"), "import:serde::Serialize");
    assert_eq!(extract_rust_deps(src, "S2"), "import:glob_pkg::*");
    assert_eq!(
        extract_rust_deps(src, "with_proc_macro"),
        "import:custom_pkg::foo\nimport:custom_pkg::my_macro"
    );
    assert_eq!(
        extract_rust_deps(src, "with_cfg_attr"),
        "import:custom_pkg::custom_attr"
    );
    assert_eq!(extract_rust_deps(src, "S3"), "import:serde::Serialize");
    assert_eq!(extract_rust_deps(src, "S4"), "import:my_serde");
    assert_eq!(
        extract_rust_deps(src, "with_scoped_cfg_attr"),
        "import:my_serde"
    );
    assert_eq!(
        extract_rust_deps(src, "with_doc_macro"),
        "call:custom_pkg::my_macro!\nimport:custom_pkg::my_macro"
    );
}

#[test]
fn test_rust_cfg_attr_value_rhs_matches_direct_doc_macro_const_and_custom_attrs() {
    // Arrange (Pass 40 #8)
    let src = concat!(
        "use docs_pkg::{my_doc, MY_CONST, MY_ARG, custom_attr};\n",
        "use docs_mod as dm;\n",
        "use glob_pkg::*;\n",
        "fn my_doc() {}\n",
        "#[doc = my_doc!(\"hello \", MY_ARG)]\n",
        "pub fn direct_doc_macro() {}\n",
        "#[cfg_attr(all(), doc = my_doc!(\"hello \", MY_ARG))]\n",
        "pub fn cfg_doc_macro() {}\n",
        "#[doc = MY_CONST]\n",
        "pub fn direct_doc_const() {}\n",
        "#[cfg_attr(all(), doc = MY_CONST)]\n",
        "pub fn cfg_doc_const() {}\n",
        "#[cfg_attr(all(), doc = dm::my_doc!(MY_ARG))]\n",
        "pub fn cfg_scoped_doc_macro() {}\n",
        "#[cfg_attr(all(), doc = concat!(\"a\", my_doc!(MY_ARG)))]\n",
        "pub fn cfg_nested_concat() {}\n",
        "#[cfg_attr(all(), custom_attr = my_doc!(MY_ARG))]\n",
        "pub fn cfg_custom_eq_macro() {}\n",
        "#[cfg_attr(all(), custom_attr = MY_CONST)]\n",
        "pub fn cfg_custom_eq_const() {}\n",
        "#[cfg_attr(all(), doc = \"plain literal\")]\n",
        "pub fn cfg_doc_literal() {}\n",
        "#[cfg_attr(all(), cfg_attr(all(), doc = my_doc!(MY_ARG)))]\n",
        "pub fn nested_cfg_doc_macro() {}\n",
        "#[cfg_attr(all(), doc = UNKNOWN_CONST)]\n",
        "pub fn cfg_doc_unknown_retains_glob() {}\n",
    );

    // Act & Assert: parity between direct #[doc = ...] and #[cfg_attr(..., doc = ...)]
    assert_eq!(
        extract_rust_deps(src, "cfg_doc_macro"),
        extract_rust_deps(src, "direct_doc_macro")
    );
    assert_eq!(
        extract_rust_deps(src, "cfg_doc_macro"),
        "call:docs_pkg::my_doc!\nimport:docs_pkg::MY_ARG\nimport:docs_pkg::my_doc"
    );
    assert_eq!(
        extract_rust_deps(src, "cfg_doc_const"),
        extract_rust_deps(src, "direct_doc_const")
    );
    assert_eq!(
        extract_rust_deps(src, "cfg_doc_const"),
        "import:docs_pkg::MY_CONST"
    );
    assert_eq!(
        extract_rust_deps(src, "cfg_scoped_doc_macro"),
        "call:docs_mod::my_doc!\nimport:docs_mod\nimport:docs_pkg::MY_ARG"
    );
    assert_eq!(
        extract_rust_deps(src, "cfg_nested_concat"),
        "call:concat!\ncall:docs_pkg::my_doc!\nimport:docs_pkg::MY_ARG\nimport:docs_pkg::my_doc\nimport:glob_pkg::*"
    );
    assert_eq!(
        extract_rust_deps(src, "cfg_custom_eq_macro"),
        "call:docs_pkg::my_doc!\nimport:docs_pkg::MY_ARG\nimport:docs_pkg::custom_attr\nimport:docs_pkg::my_doc"
    );
    assert_eq!(
        extract_rust_deps(src, "cfg_custom_eq_const"),
        "import:docs_pkg::MY_CONST\nimport:docs_pkg::custom_attr"
    );
    assert_eq!(extract_rust_deps(src, "cfg_doc_literal"), "");
    assert_eq!(
        extract_rust_deps(src, "nested_cfg_doc_macro"),
        "call:docs_pkg::my_doc!\nimport:docs_pkg::MY_ARG\nimport:docs_pkg::my_doc"
    );
    assert_eq!(
        extract_rust_deps(src, "cfg_doc_unknown_retains_glob"),
        "import:glob_pkg::*"
    );
}

#[test]
fn test_rust_cfg_attr_value_deeply_nested_token_trees_fail_closed() {
    // Arrange (Pass 40 #8): deeply nested `token_tree`s inside `cfg_attr(..., doc = ...)` fail closed.
    use crate::errors::ClaimLockError;
    use crate::models::IssueKind;

    let open = "(".repeat(260);
    let close = ")".repeat(260);
    let src = format!("#[cfg_attr(all(), doc = my_doc!{open}x{close})]\npub fn deep_doc() {{}}\n");
    let parsed = ParsedSource::new(
        LanguageId::Rust,
        src.clone(),
        parse_source(LanguageId::Rust, &src).unwrap(),
    );

    // Act
    let err = extract_from_tree_cached(&parsed, Some("deep_doc"), SliceKind::Deps, "deep.rs")
        .unwrap_err();

    // Assert
    assert!(
        matches!(
            err,
            ClaimLockError::TargetResolution {
                kind: IssueKind::Broken,
                ref detail,
                ..
            } if detail.contains("AST nesting depth")
        ),
        "expected AST nesting depth error, got: {err:?}"
    );
}

#[test]
fn test_rust_nested_cfg_attr_depth_limit_fails_closed_monotonically() {
    // Arrange (Pass 41 #2): nested `cfg_attr` must fail closed monotonically for all N >= 255,
    // including `doc = f!()`, `doc = MY_C`, and custom-attr `token_tree` arguments.
    use crate::errors::ClaimLockError;
    use crate::models::IssueKind;

    let make_doc_macro = |n: usize| {
        format!(
            "macro_rules! f {{ () => {{ \"hi\" }}; }}\n#[{}doc = f!(){}]\npub fn g() {{}}\n",
            "cfg_attr(all(), ".repeat(n),
            ")".repeat(n),
        )
    };
    let ok_src = make_doc_macro(254);
    assert_eq!(extract_rust_deps(&ok_src, "g"), "call:f!");

    for n in [255usize, 256, 257, 260] {
        let src = make_doc_macro(n);
        let parsed = ParsedSource::new(
            LanguageId::Rust,
            src.clone(),
            parse_source(LanguageId::Rust, &src).unwrap(),
        );
        let err = extract_from_tree_cached(&parsed, Some("g"), SliceKind::Deps, "g").unwrap_err();
        assert!(
            matches!(
                err,
                ClaimLockError::TargetResolution {
                    kind: IssueKind::Broken,
                    ref detail,
                    ..
                } if detail.contains("AST nesting depth exceeds limit of 256")
            ),
            "expected monotonic AST nesting depth error at N={n}, got: {err:?}"
        );
    }

    let const_deep = format!(
        "use ext::MY_C;\n#[{}doc = MY_C{}]\npub fn deep() {{}}\n",
        "cfg_attr(all(), ".repeat(260),
        ")".repeat(260),
    );
    let const_parsed = ParsedSource::new(
        LanguageId::Rust,
        const_deep.clone(),
        parse_source(LanguageId::Rust, &const_deep).unwrap(),
    );
    assert!(
        extract_from_tree_cached(&const_parsed, Some("deep"), SliceKind::Deps, "deep")
            .unwrap_err()
            .to_string()
            .contains("AST nesting depth exceeds limit of 256")
    );

    let custom_tt_deep = format!(
        "use ext::{{my_attr, MY_ARG}};\n#[{}my_attr(MY_ARG){}]\npub fn custom_deep() {{}}\n",
        "cfg_attr(all(), ".repeat(255),
        ")".repeat(255),
    );
    let custom_parsed = ParsedSource::new(
        LanguageId::Rust,
        custom_tt_deep.clone(),
        parse_source(LanguageId::Rust, &custom_tt_deep).unwrap(),
    );
    assert!(
        extract_from_tree_cached(
            &custom_parsed,
            Some("custom_deep"),
            SliceKind::Deps,
            "custom_deep"
        )
        .unwrap_err()
        .to_string()
        .contains("AST nesting depth exceeds limit of 256")
    );
}

#[test]
fn test_rust_cfg_attr_value_skips_lifetimes_fields_and_struct_labels_preserving_values() {
    // Arrange (Pass 41 #11): `custom` is imported so zero spurious glob retention is also verified.
    let src = concat!(
        "use ext::{a, bar, base, custom, my_m, my_val, x, S};\n",
        "use glob_pkg::*;\n",
        "#[cfg_attr(all(), doc = my_m!('a))]\n",
        "pub fn lifetime_in_macro() {}\n",
        "#[cfg_attr(all(), doc = my_m!('a' + bar))]\n",
        "pub fn char_literal_then_ident() {}\n",
        "#[cfg_attr(all(), doc = my_m!('a' bar))]\n",
        "pub fn char_literal_adjacent_ident() {}\n",
        "#[cfg_attr(all(), custom = 'a)]\n",
        "pub fn custom_lifetime() {}\n",
        "#[cfg_attr(all(), custom = x.bar.a)]\n",
        "pub fn custom_field_access() {}\n",
        "#[cfg_attr(all(), custom = ..bar)]\n",
        "pub fn custom_range_expr() {}\n",
        "#[cfg_attr(all(), custom = S { bar: 1 })]\n",
        "pub fn custom_struct_literal_const() {}\n",
        "#[cfg_attr(all(), custom = S { bar: my_val, ..base })]\n",
        "pub fn custom_struct_literal_value() {}\n",
        "#[cfg_attr(all(), custom = S { bar })]\n",
        "pub fn custom_struct_shorthand() {}\n",
    );

    // Act & Assert
    assert_eq!(
        extract_rust_deps(src, "lifetime_in_macro"),
        "call:ext::my_m!\nimport:ext::my_m"
    );
    assert_eq!(
        extract_rust_deps(src, "char_literal_then_ident"),
        "call:ext::my_m!\nimport:ext::bar\nimport:ext::my_m"
    );
    assert_eq!(
        extract_rust_deps(src, "char_literal_adjacent_ident"),
        "call:ext::my_m!\nimport:ext::bar\nimport:ext::my_m"
    );
    assert_eq!(
        extract_rust_deps(src, "custom_lifetime"),
        "import:ext::custom"
    );
    assert_eq!(
        extract_rust_deps(src, "custom_field_access"),
        "import:ext::custom\nimport:ext::x"
    );
    assert_eq!(
        extract_rust_deps(src, "custom_range_expr"),
        "import:ext::bar\nimport:ext::custom"
    );
    assert_eq!(
        extract_rust_deps(src, "custom_struct_literal_const"),
        "import:ext::S\nimport:ext::custom"
    );
    assert_eq!(
        extract_rust_deps(src, "custom_struct_literal_value"),
        "import:ext::S\nimport:ext::base\nimport:ext::custom\nimport:ext::my_val"
    );
    assert_eq!(
        extract_rust_deps(src, "custom_struct_shorthand"),
        "import:ext::S\nimport:ext::bar\nimport:ext::custom"
    );
}

#[test]
fn test_rust_pass42_edition_2024_unsafe_builtin_attributes_do_not_emit_imports_or_globs() {
    // Arrange (Pass 42 #29): Rust 2024 `#[unsafe(no_mangle)]`, `#[unsafe(export_name = ...)]`,
    // `#[unsafe(link_section = ...)]`, `#[unsafe(naked)]`, and `#[cfg_attr(..., unsafe(...))]`
    let src = concat!(
        "use crate::ext::*;\n",
        "use crate::ext::{no_mangle, export_name, link_section, naked};\n",
        "#[unsafe(no_mangle)]\n",
        "pub extern \"C\" fn exported_fn() {}\n",
        "#[unsafe(export_name = \"custom_sym\")]\n",
        "pub extern \"C\" fn renamed_fn() {}\n",
        "#[unsafe(link_section = \".text\")]\n",
        "pub fn sectioned_fn() {}\n",
        "#[unsafe(naked)]\n",
        "pub extern \"C\" fn naked_fn() {}\n",
        "#[cfg_attr(all(), unsafe(no_mangle))]\n",
        "pub extern \"C\" fn cfg_unsafe_fn() {}\n",
    );

    // Act & Assert
    assert_eq!(extract_rust_deps(src, "exported_fn"), "");
    assert_eq!(extract_rust_deps(src, "renamed_fn"), "");
    assert_eq!(extract_rust_deps(src, "sectioned_fn"), "");
    assert_eq!(extract_rust_deps(src, "naked_fn"), "");
    assert_eq!(extract_rust_deps(src, "cfg_unsafe_fn"), "");
}

#[test]
fn test_rust_pass48_explicitly_imported_shadowable_builtin_attrs_emit_imports() {
    // Arrange (#24): explicitly imported proc-macro attrs that `rustc` allows to shadow prelude
    // attributes (`test`, `bench`, `global_allocator`, `align`, `diagnostic`) emit `import:` deps,
    // while unimported occurrences still skip built-in attrs without retaining globs.
    let imported = concat!(
        "use pm::{test, bench, global_allocator, align, diagnostic, arg};\n",
        "use ext::*;\n",
        "#[test]\n",
        "pub fn my_test() {}\n",
        "#[cfg_attr(all(), test)]\n",
        "pub fn my_cfg_test() {}\n",
        "#[test(arg)]\n",
        "pub fn my_test_with_arg() {}\n",
        "#[bench]\n",
        "pub fn my_bench() {}\n",
        "#[global_allocator]\n",
        "pub static MY_ALLOC: u8 = 0;\n",
        "#[align]\n",
        "pub struct MyAlign;\n",
        "#[diagnostic]\n",
        "pub fn my_diag() {}\n",
    );
    let unimported = concat!(
        "use ext::*;\n",
        "#[test]\n",
        "pub fn std_test() {}\n",
        "#[cfg_attr(all(), test)]\n",
        "pub fn std_cfg_test() {}\n",
        "#[bench]\n",
        "pub fn std_bench() {}\n",
    );

    // Act & Assert
    assert_eq!(extract_rust_deps(imported, "my_test"), "import:pm::test");
    assert_eq!(
        extract_rust_deps(imported, "my_cfg_test"),
        "import:pm::test"
    );
    assert_eq!(
        extract_rust_deps(imported, "my_test_with_arg"),
        "import:pm::arg\nimport:pm::test"
    );
    assert_eq!(extract_rust_deps(imported, "my_bench"), "import:pm::bench");
    assert_eq!(
        extract_rust_deps(imported, "MY_ALLOC"),
        "import:pm::global_allocator"
    );
    assert_eq!(extract_rust_deps(imported, "MyAlign"), "import:pm::align");
    assert_eq!(
        extract_rust_deps(imported, "my_diag"),
        "import:pm::diagnostic"
    );
    for sel in ["std_test", "std_cfg_test", "std_bench"] {
        assert_eq!(extract_rust_deps(unimported, sel), "", "{sel}");
    }
}
