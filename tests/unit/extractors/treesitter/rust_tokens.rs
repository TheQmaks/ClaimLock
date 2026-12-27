use crate::errors::ClaimLockError;
use crate::extractors::languages::{LanguageId, parse_source};
use crate::extractors::treesitter::{ParsedSource, extract_from_tree_cached};
use crate::models::{IssueKind, SliceKind};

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
fn test_rust_macro_token_tree_resolves_relative_paths_and_skips_fields_and_struct_labels() {
    // Arrange (Pass 42 #7)
    let src = concat!(
        "mod ext { pub fn helper() -> i32 { 1 } pub fn foo() {} pub fn a() {} }\n",
        "use crate::ext::{helper, foo, a};\n",
        "pub mod inner {\n",
        "    use crate::ext::{foo, a};\n",
        "    pub struct S { pub foo: i32 }\n",
        "    pub fn check_assert() { assert_eq!(super::helper(), 1); }\n",
        "    #[doc = stringify!(super::helper)]\n",
        "    pub fn doc_stringify() {}\n",
        "    pub fn format_field(s: S) -> String { format!(\"{}\", s.foo) }\n",
        "    pub fn format_struct() -> String { format!(\"{:?}\", { let _v = S { foo: 1 }; 0 }) }\n",
        "    pub fn format_range() -> String { format!(\"{:?}\", ..foo) }\n",
        "    pub fn format_shorthand() -> String { format!(\"{:?}\", S { foo }) }\n",
        "    pub fn macro_lifetime() { my_mac!('a); }\n",
        "}\n",
    );

    // Act & Assert
    assert_eq!(
        extract_rust_deps(src, "inner.check_assert"),
        "call:assert_eq!\nimport:crate::ext::helper"
    );
    assert_eq!(
        extract_rust_deps(src, "inner.doc_stringify"),
        "call:stringify!\nimport:crate::ext::helper"
    );
    assert_eq!(extract_rust_deps(src, "inner.format_field"), "call:format!");
    assert_eq!(
        extract_rust_deps(src, "inner.format_struct"),
        "call:format!"
    );
    assert_eq!(
        extract_rust_deps(src, "inner.format_range"),
        "call:format!\nimport:crate::ext::foo"
    );
    assert_eq!(
        extract_rust_deps(src, "inner.format_shorthand"),
        "call:format!\nimport:crate::ext::foo"
    );
    assert_eq!(
        extract_rust_deps(src, "inner.macro_lifetime"),
        "call:my_mac!"
    );
}

#[test]
fn test_rust_macro_token_tree_deeply_nested_fails_closed() {
    // Arrange (Pass 42 #7 budget/depth guard)
    let open = "(".repeat(260);
    let close = ")".repeat(260);
    let src = format!("pub fn deep_mac() {{ my_mac!{open}x{close}; }}\n");
    let parsed = ParsedSource::new(
        LanguageId::Rust,
        src.clone(),
        parse_source(LanguageId::Rust, &src).unwrap(),
    );

    // Act
    let err = extract_from_tree_cached(&parsed, Some("deep_mac"), SliceKind::Deps, "deep_mac")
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
        "expected AST nesting depth error on deeply nested macro token_tree, got: {err:?}"
    );
}

#[test]
fn test_rust_pass43_macro_token_tree_resolves_type_aliases_and_type_shadows_without_glob_fp() {
    // Arrange (Pass 43 #14)
    let src = concat!(
        "use dep::*;\n",
        "macro_rules! my_mac { ($($t:tt)*) => {}; }\n",
        "fn type_name<T>() {}\n",
        "fn arr<const N: usize>() {}\n",
        "pub struct Braced { pub x: i32 }\n",
        "use self::Braced as Alias;\n",
        "pub fn run_type_shadow<T>() { my_mac!(type_name::<T>()); }\n",
        "pub fn run_const_shadow<const N: usize>() { my_mac!(arr::<N>()); }\n",
        "pub fn run_local_braced() { my_mac!(Braced { x: 1 }); }\n",
        "pub fn run_type_alias() { my_mac!(type_name::<Alias>()); my_mac!(Alias { x: 1 }); }\n",
        "pub fn run_scoped_type_alias() { my_mac!(self::Alias { x: 1 }); }\n",
        "pub fn run_block_local_braced() { struct LocalBraced { a: i32 } my_mac!(LocalBraced { a: 1 }); }\n",
        "pub fn run_value_shadow_type_alias() { let Alias = 1; my_mac!(Alias { x: Alias }); }\n",
        "pub fn run_real_unresolved() { my_mac!(FromGlob); }\n",
    );

    // Act & Assert
    assert_eq!(extract_rust_deps(src, "run_type_shadow"), "call:my_mac!");
    assert_eq!(extract_rust_deps(src, "run_const_shadow"), "call:my_mac!");
    assert_eq!(extract_rust_deps(src, "run_local_braced"), "call:my_mac!");
    assert_eq!(
        extract_rust_deps(src, "run_type_alias"),
        "call:my_mac!\nimport:self::Braced"
    );
    assert_eq!(
        extract_rust_deps(src, "run_scoped_type_alias"),
        "call:my_mac!\nimport:self::Braced"
    );
    assert_eq!(
        extract_rust_deps(src, "run_block_local_braced"),
        "call:my_mac!"
    );
    assert_eq!(
        extract_rust_deps(src, "run_value_shadow_type_alias"),
        "call:my_mac!\nimport:self::Braced"
    );
    assert_eq!(
        extract_rust_deps(src, "run_real_unresolved"),
        "call:my_mac!\nimport:dep::*"
    );
}

#[test]
fn test_rust_pass44_macro_token_tree_retains_glob_on_single_ns_shadow_in_ambiguous_pos() {
    // Arrange (Pass 44 #10): ambiguous bare idents in macros may expand in either Value or Type
    // position, so single-ns local shadows or single-ns imports must retain active `dep::*` globs.
    let r2a = concat!(
        "mod dep { pub fn S() -> i32 { 42 } }\n",
        "use dep::*;\n",
        "pub fn run() -> i32 { struct S {} macro_rules! call_it { ($x:ident) => { $x() }; } call_it!(S) }\n",
    );
    let r2b = concat!(
        "mod dep { pub trait S { fn v() -> i32 { 42 } } impl S for () {} }\n",
        "use dep::*;\n",
        "pub fn run() -> i32 { let S = 1; macro_rules! mk { ($x:ident) => { <() as $x>::v() }; } let _ = S; mk!(S) }\n",
    );
    let r2c = concat!(
        "mod dep { pub fn S() -> i32 { 42 } }\n",
        "mod other { pub struct S {} }\n",
        "use dep::*;\n",
        "use other::S;\n",
        "pub fn run<S>() -> i32 { macro_rules! call_it { ($x:ident) => { $x() }; } call_it!(S) }\n",
    );
    let r_ty_only_tok = concat!(
        "mod dep { pub fn std() -> usize { 7 } }\n",
        "mod other { pub struct std {} }\n",
        "use dep::*;\n",
        "use crate::other::std;\n",
        "pub fn run() -> usize { macro_rules! call_it { ($x:ident) => { $x() }; } call_it!(std) }\n",
    );
    let unambiguous_type_pos = concat!(
        "use dep::*;\n",
        "macro_rules! my_mac { ($($t:tt)*) => {}; }\n",
        "fn type_name<T>() {}\n",
        "pub fn run_struct_std() { struct std {} my_mac!(type_name::<std>()); }\n",
        "pub fn run_generic_param<S>() { my_mac!(type_name::<S>()); }\n",
    );

    // Act & Assert: ambiguous single-ident macro args keep `import:dep::*`
    assert_eq!(
        extract_rust_deps(r2a, "run"),
        "call:call_it!\nimport:dep::*"
    );
    assert_eq!(extract_rust_deps(r2b, "run"), "call:mk!\nimport:dep::*");
    assert_eq!(
        extract_rust_deps(r2c, "run"),
        "call:call_it!\nimport:dep::*"
    );
    let d_ty_only = extract_rust_deps(r_ty_only_tok, "run");
    assert!(
        d_ty_only.contains("import:crate::other::std") && d_ty_only.contains("import:dep::*"),
        "r_ty_only_tok missing dep::*: {d_ty_only:?}"
    );

    // Act & Assert: unambiguous turbofish type positions still avoid false `import:dep::*`
    assert_eq!(
        extract_rust_deps(unambiguous_type_pos, "run_struct_std"),
        "call:my_mac!"
    );
    assert_eq!(
        extract_rust_deps(unambiguous_type_pos, "run_generic_param"),
        "call:my_mac!"
    );
}

#[test]
fn test_rust_pass45_h14_h15_m38_token_ns_where_clause_and_nested_turbofish() {
    // Arrange (#14): bare `<`/`>>` shifts and `{}` blocks after control-flow/expr tokens
    // must keep `TokenNsHint::Any` so `ext_vals::*` is NOT pruned by Type-only locals.
    let h14_src = concat!(
        "mod local_types {\n",
        "    pub struct VAL {}\n",
        "    pub struct FLAG {}\n",
        "    pub struct LIMIT {}\n",
        "    pub struct OPT {}\n",
        "}\n",
        "use self::local_types::*;\n",
        "use ext_vals::*;\n",
        "macro_rules! run { ($($t:tt)*) => {}; }\n",
        "pub fn shift(x: usize) { run!(x < VAL >> 1); }\n",
        "pub fn if_not() { run!(if !FLAG {}); }\n",
        "pub fn for_range() { run!(for _ in 0..LIMIT {}); }\n",
        "pub fn if_let() { run!(if let Some(x) = OPT {}); }\n",
        "pub fn if_eq(x: usize) { run!(if x == VAL {}); }\n",
    );

    // Arrange (#15): `where MyType: Send` in braced macro body must emit `MyType`,
    // while actual struct literals `S { bar: 1 }` and `S::<u8> { bar: 1 }` skip `bar:`.
    let h15_src = concat!(
        "mod defs { pub struct MyType; }\n",
        "use defs::MyType;\n",
        "pub struct S { pub bar: u8 }\n",
        "use dep::*;\n",
        "macro_rules! run { ($($t:tt)*) => {}; }\n",
        "pub fn where_in_braced() { run! { fn check() where MyType: Send {} } }\n",
        "pub fn real_struct_lit() { run!(S { bar: 1 }); }\n",
        "pub fn turbofish_struct_lit() { run!(S::<u8> { bar: 1 }); }\n",
    );

    // Arrange (#38): nested `<...>` and `>>` inside turbofish keep `foo` ValueOnly and
    // nested args (`Option`, `Bar`) TypeOrConst, including explicit `use` disambiguation.
    let m38_src = concat!(
        "mod ty_mod { pub struct foo {} pub struct Bar {} }\n",
        "mod val_mod { pub fn foo<A, B>() {} pub fn Bar() {} }\n",
        "use ty_mod::foo;\n",
        "use val_mod::foo;\n",
        "use val_mod::Bar;\n",
        "use ty_mod::Bar;\n",
        "pub struct T;\n",
        "macro_rules! run { ($($t:tt)*) => {}; }\n",
        "pub fn nested_vec() { run!(foo::<Vec<u8>>()); }\n",
        "pub fn nested_opt_bar() { run!(foo::<Option<T>, Bar>()); }\n",
    );

    // Act & Assert (#14)
    for sel in ["shift", "if_not", "for_range", "if_let", "if_eq"] {
        let deps = extract_rust_deps(h14_src, sel);
        assert!(
            deps.contains("import:ext_vals::*"),
            "#14 {sel} falsely pruned value wildcard: {deps:?}"
        );
    }

    // Act & Assert (#15)
    let d_where = extract_rust_deps(h15_src, "where_in_braced");
    let d_struct = extract_rust_deps(h15_src, "real_struct_lit");
    let d_tf_struct = extract_rust_deps(h15_src, "turbofish_struct_lit");
    assert!(
        d_where.contains("import:defs::MyType"),
        "#15 dropped where-bound type: {d_where:?}"
    );
    assert!(
        !d_struct.contains("import:dep::*"),
        "#15 leaked struct field label as dep: {d_struct:?}"
    );
    assert!(
        !d_tf_struct.contains("import:dep::*"),
        "#15 leaked turbofish struct field label as dep: {d_tf_struct:?}"
    );

    // Act & Assert (#38)
    let d_vec = extract_rust_deps(m38_src, "nested_vec");
    let d_opt_bar = extract_rust_deps(m38_src, "nested_opt_bar");
    assert!(
        d_vec.contains("import:val_mod::foo") && !d_vec.contains("import:ty_mod::foo"),
        "#38 nested Vec turbofish: {d_vec:?}"
    );
    assert!(
        d_opt_bar.contains("import:val_mod::foo")
            && d_opt_bar.contains("import:ty_mod::Bar")
            && !d_opt_bar.contains("import:ty_mod::foo")
            && !d_opt_bar.contains("import:val_mod::Bar"),
        "#38 nested Option<T>, Bar turbofish: {d_opt_bar:?}"
    );
}

#[test]
fn test_rust_pass48_ctrl_header_exprs_do_not_misclassify_as_struct_literals() {
    // Arrange (#28): `if`/`while`/`match`/`for` condition expressions ending with an ident
    // before `{ ... }` must keep `TokenNsHint::Any` so ValueOnly imports are never dropped,
    // while real struct literals outside control-flow headers stay `TypeOnly`.
    let src = concat!(
        "mod cfg_mod { pub const FLAG: usize = 1; pub struct MyStruct { pub x: usize } }\n",
        "mod val_mod { pub fn MyStruct() {} }\n",
        "use crate::cfg_mod::FLAG;\n",
        "use crate::cfg_mod::MyStruct;\n",
        "use crate::val_mod::MyStruct;\n",
        "macro_rules! run { ($($t:tt)*) => {}; }\n",
        "pub fn if_bitand(a: usize, x: i32) { run!(if a & FLAG { x } else { 0 }); }\n",
        "pub fn while_bitor(a: usize) { run!(while a | FLAG { break; }); }\n",
        "pub fn match_add(a: usize) { run!(match a + FLAG { _ => 0 }); }\n",
        "pub fn for_xor(a: usize) { run!(for _ in a ^ FLAG { break; }); }\n",
        "pub fn if_grouped(a: usize, b: bool, c: bool, x: i32) { run!(if a && (b || c) & FLAG { x }); }\n",
        "pub fn struct_after_plus(a: usize) { run!(let s = a + MyStruct { x: 1 };); }\n",
        "pub fn match_guard_then_struct(a: usize) { run!(match x { A if a & FLAG => 1, B => MyStruct { x: 1 } }); }\n",
        "pub fn struct_in_if_body(cond: bool) { run!(if cond { MyStruct { x: 1 } }); }\n",
    );

    // Act & Assert
    for sel in [
        "if_bitand",
        "while_bitor",
        "match_add",
        "for_xor",
        "if_grouped",
    ] {
        let deps = extract_rust_deps(src, sel);
        assert!(
            deps.contains("import:crate::cfg_mod::FLAG"),
            "#28 {sel} dropped FLAG: {deps:?}"
        );
    }
    for sel in ["struct_after_plus", "struct_in_if_body"] {
        let deps = extract_rust_deps(src, sel);
        assert!(
            deps.contains("import:crate::cfg_mod::MyStruct")
                && !deps.contains("import:crate::val_mod::MyStruct"),
            "#28 {sel} should keep MyStruct TypeOnly: {deps:?}"
        );
    }
    let d_guard = extract_rust_deps(src, "match_guard_then_struct");
    assert!(
        d_guard.contains("import:crate::cfg_mod::FLAG")
            && d_guard.contains("import:crate::cfg_mod::MyStruct")
            && !d_guard.contains("import:crate::val_mod::MyStruct"),
        "#28 match_guard_then_struct mismatch: {d_guard:?}"
    );
}
