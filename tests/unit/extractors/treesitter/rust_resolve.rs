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
fn test_rust_same_scope_items_and_type_only_extern_crate_namespaces() {
    // Arrange (#12)
    let src = concat!(
        "use crate::ext::foo;\n",
        "fn foo() {}\n",
        "pub fn call_foo() { foo(); }\n",
        "pub fn type_foo(_: foo::Bar) {}\n",
        "use crate::ext::Foo;\n",
        "pub struct Foo {}\n",
        "pub fn use_struct(x: Foo) -> Foo { Foo(); x }\n",
        "extern crate core;\n",
        "fn core() {}\n",
        "pub fn call_core() { core(); }\n",
        "pub fn use_core_type(_: core::fmt::Error) {}\n",
        "extern crate alloc;\n",
        "pub fn call_alloc_val() { alloc(); }\n",
        "use crate::ext::Unit;\n",
        "pub struct Unit;\n",
        "pub fn use_unit(u: Unit) { let _ = (u, Unit); Unit!(); }\n",
    );

    // Act & Assert
    assert_eq!(extract_rust_deps(src, "call_foo"), "call:foo");
    assert_eq!(extract_rust_deps(src, "type_foo"), "import:crate::ext::foo");
    assert_eq!(
        extract_rust_deps(src, "use_struct"),
        "call:crate::ext::Foo\nimport:crate::ext::Foo"
    );
    assert_eq!(extract_rust_deps(src, "call_core"), "call:core");
    assert_eq!(extract_rust_deps(src, "use_core_type"), "import:core");
    assert_eq!(extract_rust_deps(src, "call_alloc_val"), "call:alloc");
    assert_eq!(
        extract_rust_deps(src, "use_unit"),
        "call:crate::ext::Unit!\nimport:crate::ext::Unit"
    );
}

#[test]
fn test_rust_aliased_relative_module_roots_and_extern_crate_self() {
    // Arrange (#16)
    let src = concat!(
        "use v1::helper;\n",
        "use v1::MyType;\n",
        "extern crate self as my_crate;\n",
        "use crate as root_mod;\n",
        "use self as this_mod;\n",
        "pub fn via_root() { root_mod::helper(); }\n",
        "pub fn via_self() { this_mod::helper(); }\n",
        "pub fn via_extern_self() { my_crate::helper(); }\n",
        "pub mod inner {\n",
        "    use super as parent;\n",
        "    use parent::helper as parent_h;\n",
        "    pub fn via_parent(_: parent::MyType) { parent::helper(); }\n",
        "    pub fn via_parent_use() { parent_h(); }\n",
        "    pub fn via_extern_self_in_mod(_: my_crate::MyType) { my_crate::helper(); }\n",
        "    pub mod deep {\n",
        "        use super::super as gp;\n",
        "        use super::parent as gp_reexport;\n",
        "        pub fn via_gp(_: gp::MyType) { gp::helper(); }\n",
        "        pub fn via_reexport() { gp_reexport::helper(); }\n",
        "    }\n",
        "    pub mod via_glob {\n",
        "        use super as parent;\n",
        "        use parent::*;\n",
        "        pub fn run() { parent_h(); }\n",
        "    }\n",
        "    pub mod via_crate_glob {\n",
        "        use my_crate::*;\n",
        "        pub fn run() { helper(); }\n",
        "    }\n",
        "}\n",
    );

    // Act & Assert
    for (sel, expected_call, expected_imp) in [
        ("via_root", "call:v1::helper", "import:v1::helper"),
        ("via_self", "call:v1::helper", "import:v1::helper"),
        ("via_extern_self", "call:v1::helper", "import:v1::helper"),
        ("inner.via_parent", "call:v1::helper", "import:v1::MyType"),
        (
            "inner.via_parent_use",
            "call:v1::helper",
            "import:v1::helper",
        ),
        (
            "inner.via_extern_self_in_mod",
            "call:v1::helper",
            "import:v1::MyType",
        ),
        ("inner.deep.via_gp", "call:v1::helper", "import:v1::MyType"),
        (
            "inner.deep.via_reexport",
            "call:v1::helper",
            "import:v1::helper",
        ),
        ("inner.via_glob.run", "call:v1::helper", "import:v1::helper"),
        (
            "inner.via_crate_glob.run",
            "call:v1::helper",
            "import:v1::helper",
        ),
    ] {
        let deps = extract_rust_deps(src, sel);
        assert!(
            deps.contains(expected_call),
            "{sel} missing {expected_call}: {deps:?}"
        );
        assert!(
            deps.contains(expected_imp),
            "{sel} missing {expected_imp}: {deps:?}"
        );
    }
}

#[test]
fn test_rust_chained_aliased_use_and_extern_crate_canonicalize() {
    // Arrange (Pass 40 #1)
    let src = concat!(
        "use std::collections as col;\n",
        "use col::BTreeMap;\n",
        "use col::hash_map as hm;\n",
        "use hm::Entry;\n",
        "extern crate std as my_std;\n",
        "use my_std::collections::HashMap as MyMap;\n",
        "use my_std as s2;\n",
        "use s2::collections::BTreeSet as MySet;\n",
        "pub fn use_root_chain(_: BTreeMap<u8, u8>, _: Entry<u8, u8>) {\n",
        "    let _ = BTreeMap::<u8, u8>::new();\n",
        "}\n",
        "pub fn use_extern_chain(_: MyMap<u8, u8>, _: MySet<u8>) {\n",
        "    let _ = MyMap::<u8, u8>::new();\n",
        "}\n",
        "pub mod inner {\n",
        "    use my_std::collections::HashMap as InnerMap;\n",
        "    pub fn run(_: InnerMap<u8, u8>) {\n",
        "        let _ = InnerMap::<u8, u8>::new();\n",
        "    }\n",
        "}\n",
        "pub fn fn_local_chain() {\n",
        "    use std::collections as local_col;\n",
        "    use local_col::VecDeque;\n",
        "    let _ = VecDeque::<u8>::new();\n",
        "}\n",
        "pub fn fn_local_unused_chain() {\n",
        "    use std::collections as local_col;\n",
        "    use local_col::VecDeque;\n",
        "}\n",
    );

    // Act
    let root_chain = extract_rust_deps(src, "use_root_chain");
    let extern_chain = extract_rust_deps(src, "use_extern_chain");
    let inner_chain = extract_rust_deps(src, "inner.run");
    let fn_local = extract_rust_deps(src, "fn_local_chain");
    let fn_local_unused = extract_rust_deps(src, "fn_local_unused_chain");

    // Assert: canonical paths emitted across root, extern crate, inner mod, and fn-local scopes
    assert_eq!(
        root_chain,
        "call:std::collections::BTreeMap::new\nimport:std::collections::BTreeMap\nimport:std::collections::hash_map::Entry"
    );
    assert_eq!(
        extern_chain,
        "call:std::collections::HashMap::new\nimport:std::collections::BTreeSet\nimport:std::collections::HashMap"
    );
    assert_eq!(
        inner_chain,
        "call:std::collections::HashMap::new\nimport:std::collections::HashMap"
    );
    assert!(
        fn_local.contains("call:std::collections::VecDeque::new")
            && fn_local.contains("import:std::collections::VecDeque"),
        "unexpected fn_local deps: {fn_local:?}"
    );
    assert!(
        fn_local_unused.contains("import:std::collections::VecDeque"),
        "unexpected fn_local_unused deps: {fn_local_unused:?}"
    );
}

#[test]
fn test_rust_chained_aliased_use_cycles_and_oversized_paths_fail_closed() {
    // Arrange (Pass 40 #1)
    use std::fmt::Write as _;

    use crate::errors::ClaimLockError;
    use crate::models::IssueKind;

    let cyclic_src = concat!(
        "use b::x as a;\n",
        "use a::y as b;\n",
        "pub fn cyclic() { a(); }\n",
    );
    let seg = "s".repeat(4_000);
    let mut long_path_src = format!("use base::{seg} as a0;\n");
    for i in 1..=20usize {
        writeln!(long_path_src, "use a{}::{seg} as a{i};", i - 1).unwrap();
    }
    long_path_src.push_str("pub fn deep_path() { a20(); }\n");

    // Act
    let cyclic_parsed = ParsedSource::new(
        LanguageId::Rust,
        cyclic_src.to_owned(),
        parse_source(LanguageId::Rust, cyclic_src).unwrap(),
    );
    let cyclic_err =
        extract_from_tree_cached(&cyclic_parsed, Some("cyclic"), SliceKind::Deps, "cyclic")
            .unwrap_err();
    let long_parsed = ParsedSource::new(
        LanguageId::Rust,
        long_path_src.clone(),
        parse_source(LanguageId::Rust, &long_path_src).unwrap(),
    );
    let long_err =
        extract_from_tree_cached(&long_parsed, Some("deep_path"), SliceKind::Deps, "deep")
            .unwrap_err();

    // Assert: cycles and oversized path expansions fail closed deterministically
    assert!(
        matches!(
            cyclic_err,
            ClaimLockError::TargetResolution {
                kind: IssueKind::Broken,
                ref detail,
                ..
            } if detail.contains("nesting depth")
        ),
        "expected scope depth error on cyclic alias chain, got: {cyclic_err:?}"
    );
    assert!(
        matches!(
            long_err,
            ClaimLockError::TargetResolution {
                kind: IssueKind::Broken,
                ref detail,
                ..
            } if detail.contains("extraction budget")
        ),
        "expected path budget error on oversized chained alias, got: {long_err:?}"
    );
}

#[test]
fn test_rust_extern_crate_and_self_prefixed_use_do_not_shadow_or_double_paths() {
    // Arrange (Pass 41 #1 repro a, both declaration orders + fn-local variant)
    let extern_src = concat!(
        "extern crate core as x;\n",
        "use x::mem::drop as d_ok;\n",
        "use x::mem::drop as x;\n",
        "pub fn ok_ext() { d_ok(1); }\n",
        "pub fn bad_ext() { x(1); }\n",
        "pub fn use_type(_: x::fmt::Error) {}\n",
    );
    let extern_reversed = concat!(
        "use x::mem::drop as x;\n",
        "use x::mem::drop as d_ok;\n",
        "extern crate core as x;\n",
        "pub fn ok_ext() { d_ok(1); }\n",
        "pub fn bad_ext() { x(1); }\n",
        "pub fn use_type(_: x::fmt::Error) {}\n",
    );
    let fn_local_src = concat!(
        "extern crate core as x;\n",
        "pub fn f() { use x::mem::drop as x; x(1); }\n",
    );

    // Act & Assert
    assert_eq!(
        extract_rust_deps(extern_src, "ok_ext"),
        "call:core::mem::drop\nimport:core::mem::drop"
    );
    assert_eq!(
        extract_rust_deps(extern_src, "bad_ext"),
        "call:core::mem::drop\nimport:core::mem::drop"
    );
    assert_eq!(extract_rust_deps(extern_src, "use_type"), "import:core");
    assert_eq!(
        extract_rust_deps(extern_reversed, "ok_ext"),
        extract_rust_deps(extern_src, "ok_ext")
    );
    assert_eq!(
        extract_rust_deps(extern_reversed, "bad_ext"),
        extract_rust_deps(extern_src, "bad_ext")
    );
    assert_eq!(
        extract_rust_deps(extern_reversed, "use_type"),
        "import:core"
    );
    let fn_local_deps = extract_rust_deps(fn_local_src, "f");
    assert!(
        fn_local_deps.contains("call:core::mem::drop")
            && fn_local_deps.contains("import:core::mem::drop"),
        "fn-local self-prefixed use over extern crate failed: {fn_local_deps:?}"
    );
}

#[test]
fn test_rust_module_alias_rebound_by_self_prefixed_value_use_resolves_cleanly() {
    // Arrange (Pass 41 #1 repro c, both declaration orders + submodule re-export + external mod)
    let local_mod_src = concat!(
        "mod ext { pub fn my_fn() {} pub struct S; }\n",
        "use ext as x;\n",
        "use x::my_fn as x;\n",
        "use ext::my_fn as y;\n",
        "pub fn g() { x(); }\n",
        "pub fn g_ref() { y(); }\n",
        "pub fn t(_: x::S) {}\n",
        "pub mod sub {\n",
        "    use super::x;\n",
        "    pub fn g() { x(); }\n",
        "    pub fn t(_: x::S) {}\n",
        "}\n",
    );
    let local_mod_reversed = concat!(
        "mod ext { pub fn my_fn() {} }\n",
        "use x::my_fn as x;\n",
        "use ext as x;\n",
        "pub fn g() { x(); }\n",
    );
    let external_mod_src = concat!(
        "use other_crate::sub as x;\n",
        "use x::my_fn as x;\n",
        "pub fn g() { x(); }\n",
        "pub fn t(_: x::Item) {}\n",
    );

    // Act & Assert
    assert_eq!(
        extract_rust_deps(local_mod_src, "g"),
        extract_rust_deps(local_mod_src, "g_ref")
    );
    assert_eq!(
        extract_rust_deps(local_mod_src, "g"),
        "call:ext::my_fn\nimport:ext::my_fn"
    );
    assert_eq!(
        extract_rust_deps(local_mod_reversed, "g"),
        "call:ext::my_fn\nimport:ext::my_fn"
    );
    assert_eq!(extract_rust_deps(local_mod_src, "t"), "import:ext");
    assert_eq!(
        extract_rust_deps(local_mod_src, "sub.g"),
        "call:ext::my_fn\nimport:ext::my_fn"
    );
    assert_eq!(extract_rust_deps(local_mod_src, "sub.t"), "import:ext");
    assert_eq!(
        extract_rust_deps(external_mod_src, "g"),
        "call:other_crate::sub::my_fn\nimport:other_crate::sub::my_fn"
    );
    assert_eq!(
        extract_rust_deps(external_mod_src, "t"),
        "import:other_crate::sub"
    );
}

#[test]
fn test_rust_dual_namespace_external_use_aliases_preserve_both_imports_across_reexports() {
    // Arrange (Pass 41 #1 repro b, both declaration orders)
    let type_first = concat!(
        "use ext_t::MyType as x;\n",
        "use ext_v::my_fn as x;\n",
        "pub mod sub {\n",
        "    use super::x;\n",
        "    pub fn f() { let _: x = x(); }\n",
        "}\n",
    );
    let value_first = concat!(
        "use ext_v::my_fn as x;\n",
        "use ext_t::MyType as x;\n",
        "pub mod sub {\n",
        "    use super::x;\n",
        "    pub fn f() { let _: x = x(); }\n",
        "}\n",
    );

    // Act
    let sub_f = extract_rust_deps(type_first, "sub.f");
    let sub_f_swapped = extract_rust_deps(value_first, "sub.f");
    let sub_mod = extract_rust_deps(type_first, "sub");

    // Assert: order-independent and retains both Type and Value imports + Value call
    assert_eq!(sub_f, sub_f_swapped);
    assert!(
        sub_f.contains("import:ext_t::MyType"),
        "sub.f dropped Type import: {sub_f:?}"
    );
    assert!(
        sub_f.contains("import:ext_v::my_fn"),
        "sub.f dropped Value import: {sub_f:?}"
    );
    assert!(
        sub_f.contains("call:ext_v::my_fn"),
        "sub.f missing Value call: {sub_f:?}"
    );
    assert!(
        sub_mod.contains("import:ext_t::MyType") && sub_mod.contains("import:ext_v::my_fn"),
        "sub mod missing re-exported multi-ns imports: {sub_mod:?}"
    );
}

#[test]
fn test_rust_multi_use_exponential_diamond_fails_closed() {
    // Arrange (Pass 41 #1 DoS guard): 2^10 multi-use diamond must hit MAX_RUST_MULTI_TARGETS
    use std::fmt::Write as _;

    use crate::errors::ClaimLockError;
    use crate::models::IssueKind;

    let mut src = String::from("use base::a as n0;\nuse base::b as n0;\n");
    for i in 1..=10usize {
        writeln!(src, "use n{}::a as n{i};", i - 1).unwrap();
        writeln!(src, "use n{}::b as n{i};", i - 1).unwrap();
    }
    src.push_str("pub fn f() { n10(); }\n");
    let parsed = ParsedSource::new(
        LanguageId::Rust,
        src.clone(),
        parse_source(LanguageId::Rust, &src).unwrap(),
    );

    // Act
    let err = extract_from_tree_cached(&parsed, Some("f"), SliceKind::Deps, "f").unwrap_err();

    // Assert
    assert!(
        matches!(
            err,
            ClaimLockError::TargetResolution {
                kind: IssueKind::Broken,
                ref detail,
                ..
            } if detail.contains("extraction budget")
        ),
        "expected path budget error on exponential multi-use diamond, got: {err:?}"
    );
}

#[test]
fn test_rust_reexported_self_and_super_module_aliases_compute_caller_relative_paths() {
    // Arrange (Pass 41 #3): all 4 repros + chained tail alias + crate-root invariance
    let src = concat!(
        "pub fn helper() {}\n",
        "pub fn root_fn() {}\n",
        "pub mod sub_root { pub const VAL: &str = \"v\"; pub fn h() {} }\n",
        "pub mod outer {\n",
        "    pub fn helper() {}\n",
        "    pub mod sub { pub fn h() {} }\n",
        "    use super as gp;\n",
        "    use gp as gp2;\n",
        "    use gp::sub_root as root_sub;\n",
        "    use self as me;\n",
        "    use crate as root_crate;\n",
        "    pub fn outer_sub() { root_sub::h(); }\n",
        "    pub mod inner {\n",
        "        use super::gp;\n",
        "        use super::gp2;\n",
        "        use super::me;\n",
        "        use super::root_sub;\n",
        "        use super::root_crate;\n",
        "        pub fn via_gp() { gp::helper(); }\n",
        "        pub fn via_gp2() { gp2::helper(); }\n",
        "        pub fn via_me() { me::helper(); }\n",
        "        pub fn via_me_sub() { me::sub::h(); }\n",
        "        pub fn via_root_sub() { root_sub::h(); }\n",
        "        pub fn via_crate() { root_crate::helper(); }\n",
        "        #[cfg_attr(all(), doc = gp::sub_root::VAL)]\n",
        "        pub fn via_cfg_attr_doc() {}\n",
        "    }\n",
        "}\n",
        "pub mod a {\n",
        "    pub mod b {\n",
        "        use super::super as root_alias;\n",
        "        pub mod c {\n",
        "            use super::root_alias;\n",
        "            pub fn f() { root_alias::root_fn(); }\n",
        "        }\n",
        "    }\n",
        "}\n",
    );

    // Act & Assert: caller-relative paths stay exact across module boundaries and cache reuse
    assert_eq!(
        extract_rust_deps(src, "outer.outer_sub"),
        "call:super::sub_root::h\nimport:super::sub_root"
    );
    assert_eq!(
        extract_rust_deps(src, "outer.inner.via_gp"),
        "call:super::super::helper\nimport:super::super"
    );
    assert_eq!(
        extract_rust_deps(src, "outer.inner.via_gp2"),
        "call:super::super::helper\nimport:super::super"
    );
    assert_eq!(
        extract_rust_deps(src, "outer.inner.via_me"),
        "call:super::helper\nimport:super"
    );
    assert_eq!(
        extract_rust_deps(src, "outer.inner.via_me_sub"),
        "call:super::sub::h\nimport:super"
    );
    assert_eq!(
        extract_rust_deps(src, "outer.inner.via_root_sub"),
        "call:super::super::sub_root::h\nimport:super::super::sub_root"
    );
    assert_eq!(
        extract_rust_deps(src, "outer.inner.via_crate"),
        "call:crate::helper\nimport:crate"
    );
    assert_eq!(
        extract_rust_deps(src, "outer.inner.via_cfg_attr_doc"),
        "import:super::super"
    );
    assert_eq!(
        extract_rust_deps(src, "a.b.c.f"),
        "call:super::super::super::root_fn\nimport:super::super::super"
    );
}

#[test]
fn test_rust_pass42_extern_prelude_and_self_prefixed_type_use_bindings() {
    // Arrange (Pass 42 #4 sub-bugs 1 & 2, verified against `rustc --edition 2021`)
    let std_macro_and_fn = concat!(
        "mod other { pub fn std() {} }\n",
        "use std::println as std;\n",
        "use crate::other::std;\n",
        "pub fn run() { std(); std!(\"hi\"); }\n",
    );
    let local_mod_and_fn = concat!(
        "mod other { pub fn x() {} }\n",
        "mod x { pub fn y() {} }\n",
        "use x::y as x;\n",
        "use crate::other::x;\n",
        "pub fn run() { x(); x!(); }\n",
    );
    let self_type_std = concat!(
        "use std::string::String as std;\n",
        "pub fn run(s: std) -> usize { s.len() }\n",
    );
    let self_type_externs = concat!(
        "extern crate core;\n",
        "extern crate core as c;\n",
        "pub mod m {\n",
        "    use core::fmt::Debug as core;\n",
        "    use c::fmt::Display as c;\n",
        "    pub fn run_core<T: core>(_: T) {}\n",
        "    pub fn run_alias<T: c>(_: T) {}\n",
        "}\n",
        "use serde::Serialize as serde;\n",
        "pub fn run_cargo<T: serde>(_: T) {}\n",
        "use crate::foo::Bar as foo;\n",
        "pub fn run_crate_self(_: foo) {}\n",
    );

    // Act
    let d1 = extract_rust_deps(std_macro_and_fn, "run");
    let d1_local = extract_rust_deps(local_mod_and_fn, "run");

    // Assert (1): no fabricated `crate::other::std::println`, retains both imports & calls
    assert!(
        !d1.contains("crate::other::std::println"),
        "fabricated path in std_macro_and_fn: {d1:?}"
    );
    assert!(
        d1.contains("call:crate::other::std")
            && d1.contains("call:std::println!")
            && d1.contains("import:crate::other::std")
            && d1.contains("import:std::println"),
        "missing expected deps: {d1:?}"
    );
    assert!(
        !d1_local.contains("crate::other::x::y")
            && d1_local.contains("call:crate::other::x")
            && d1_local.contains("import:crate::other::x"),
        "unexpected local mod deps: {d1_local:?}"
    );

    // Assert (2): self-prefixed `use` in Type ns retained alongside conservative extern fallback (#12)
    assert_eq!(
        extract_rust_deps(self_type_std, "run"),
        "import:std\nimport:std::string::String"
    );
    assert_eq!(
        extract_rust_deps(self_type_externs, "m.run_core"),
        "import:core\nimport:core::fmt::Debug"
    );
    assert_eq!(
        extract_rust_deps(self_type_externs, "m.run_alias"),
        "import:core\nimport:core::fmt::Display"
    );
    assert_eq!(
        extract_rust_deps(self_type_externs, "run_cargo"),
        "import:serde::Serialize"
    );
    assert_eq!(
        extract_rust_deps(self_type_externs, "run_crate_self"),
        "import:crate::foo::Bar"
    );
}

#[test]
fn test_rust_pass42_bare_extern_crate_alias_not_filtered_by_same_scope_fn() {
    // Arrange (Pass 42 #4 sub-bug 3, verified against `rustc --edition 2021`)
    let std_alias = concat!(
        "pub fn std() {}\n",
        "use std as s;\n",
        "pub fn run(_: Option<s::fmt::Error>) {\n",
        "    let _ = s::mem::size_of::<i32>();\n",
        "    std();\n",
        "}\n",
    );
    let ext_core_alias = concat!(
        "extern crate core as ext_core;\n",
        "pub fn ext_core() {}\n",
        "use ext_core as c;\n",
        "pub fn run(_: Option<c::fmt::Error>) {\n",
        "    let _ = c::mem::size_of::<i32>();\n",
        "    ext_core();\n",
        "}\n",
        "pub mod sub {\n",
        "    pub fn ext_core() {}\n",
        "    use ext_core as c;\n",
        "    pub fn run(_: Option<c::fmt::Error>) {\n",
        "        let _ = c::mem::size_of::<i32>();\n",
        "        ext_core();\n",
        "    }\n",
        "}\n",
    );
    let explicit_self_val_only = concat!(
        "pub fn my_fn() {}\n",
        "use self::my_fn as x;\n",
        "use crate::m::MyType as x;\n",
        "pub fn run(_: x) { x(); }\n",
    );

    // Act & Assert
    assert_eq!(
        extract_rust_deps(std_alias, "run"),
        "call:std\ncall:std::mem::size_of\nimport:std"
    );
    assert_eq!(
        extract_rust_deps(ext_core_alias, "run"),
        "call:core::mem::size_of\ncall:ext_core\nimport:core"
    );
    assert_eq!(
        extract_rust_deps(ext_core_alias, "sub.run"),
        "call:core::mem::size_of\ncall:ext_core\nimport:core"
    );
    let d_self_val = extract_rust_deps(explicit_self_val_only, "run");
    assert!(d_self_val.contains("import:crate::m::MyType"));
    assert!(d_self_val.contains("call:self::my_fn"));
}

#[test]
fn test_rust_pass42_block_scoped_crate_and_self_globs_do_not_fall_through_to_outer_block() {
    // Arrange (Pass 42 #6): block-scoped `use crate::*;`, aliased root glob, and `use self::*;`
    // over local items must resolve against the target module frame rather than outer block `use`.
    let src = concat!(
        "use v1_root::root_fn;\n",
        "use crate as root_alias;\n",
        "pub fn local_f() -> i32 { 2 }\n",
        "pub fn local_helper() -> i32 { 10 }\n",
        "pub fn crate_glob_in_nested_block() -> i32 {\n",
        "    use v2_root::root_fn;\n",
        "    { use crate::*; root_fn() }\n",
        "}\n",
        "pub fn alias_root_glob_in_nested_block() -> i32 {\n",
        "    use v2_root::root_fn;\n",
        "    { use root_alias::*; root_fn() }\n",
        "}\n",
        "pub fn self_glob_over_local_item() -> i32 {\n",
        "    use ext_v::local_f;\n",
        "    { use self::*; local_f() }\n",
        "}\n",
        "pub fn crate_glob_over_local_item() -> i32 {\n",
        "    use v2::local_helper;\n",
        "    { use crate::*; local_helper() }\n",
        "}\n",
        "pub mod child {\n",
        "    use super::*;\n",
        "    pub fn transitive_self_glob_local() -> i32 {\n",
        "        use ext_v::local_f;\n",
        "        { use self::*; local_f() }\n",
        "    }\n",
        "}\n",
    );

    // Act
    let d_crate = extract_rust_deps(src, "crate_glob_in_nested_block");
    let d_alias = extract_rust_deps(src, "alias_root_glob_in_nested_block");
    let d_self_local = extract_rust_deps(src, "self_glob_over_local_item");
    let d_crate_local = extract_rust_deps(src, "crate_glob_over_local_item");
    let d_trans = extract_rust_deps(src, "child.transitive_self_glob_local");

    // Assert
    assert!(
        d_crate.contains("call:v1_root::root_fn") && !d_crate.contains("call:v2_root::root_fn"),
        "crate::* fell through to outer block use: {d_crate:?}"
    );
    assert!(
        d_alias.contains("call:v1_root::root_fn") && !d_alias.contains("call:v2_root::root_fn"),
        "root_alias::* fell through to outer block use: {d_alias:?}"
    );
    assert!(
        d_self_local.contains("call:local_f") && !d_self_local.contains("call:ext_v::local_f"),
        "self::* over local item fell through to outer block use: {d_self_local:?}"
    );
    assert!(
        d_crate_local.contains("call:local_helper")
            && !d_crate_local.contains("call:v2::local_helper"),
        "crate::* over local item fell through to outer block use: {d_crate_local:?}"
    );
    assert!(
        d_trans.contains("call:local_f") && !d_trans.contains("call:ext_v::local_f"),
        "transitive self::* -> super::* over local item fell through: {d_trans:?}"
    );
}

#[test]
fn test_rust_pass42_super_glob_preserves_parent_macro_depth_over_non_macro_use() {
    // Arrange (Pass 42 #28): parent `use ext::foo;` (function) + `macro_rules! foo` must not
    // override `macro_rules! foo` inside `mod inner { use super::*; }`, while block-scoped
    // `use self::*;` still shadows outer `let` in Value ns.
    let src = concat!(
        "mod ext { pub fn foo() {} pub fn val() {} }\n",
        "use ext::foo;\n",
        "use ext::val;\n",
        "macro_rules! foo { () => {}; }\n",
        "pub mod inner {\n",
        "    use super::*;\n",
        "    pub fn run() { foo!(); }\n",
        "}\n",
        "pub fn block_self_glob_beats_outer_let() {\n",
        "    let val = || {};\n",
        "    { use self::*; val(); }\n",
        "}\n",
    );

    // Act & Assert
    assert_eq!(extract_rust_deps(src, "inner.run"), "call:foo!");
    let block_deps = extract_rust_deps(src, "block_self_glob_beats_outer_let");
    assert!(
        block_deps.contains("call:ext::val") && block_deps.contains("import:ext::val"),
        "block-scoped use self::* should still shadow outer let: {block_deps:?}"
    );
}

#[test]
fn test_rust_pass43_explicit_non_self_external_use_shadowing_std_and_extern_crate() {
    // Arrange (Pass 43 #13): explicit `use crate::other::...;` alongside self-prefixed `use`
    // over `std` or `extern crate core as Foo;` must retain `crate::other::...` (plus external fallback).
    let r1_std_external = concat!(
        "use crate::other::std;\n",
        "use std::f as std;\n",
        "pub fn run() { std(); }\n",
    );
    let r1_std_inline_mod = concat!(
        "mod other { pub mod std { pub fn f() {} } }\n",
        "use crate::other::std;\n",
        "use std::f as std;\n",
        "pub fn run() { std(); }\n",
    );
    let r1_ext_external = concat!(
        "extern crate core as Foo;\n",
        "pub mod inner {\n",
        "    use crate::other::Foo;\n",
        "    use Foo::f as Foo;\n",
        "    pub fn run() { Foo(); }\n",
        "}\n",
        "pub fn run_block() {\n",
        "    use crate::other::Foo;\n",
        "    use Foo::f as Foo;\n",
        "    Foo();\n",
        "}\n",
    );
    let r1_ext_inline_mod = concat!(
        "mod other { pub mod Foo { pub fn f() {} } }\n",
        "extern crate core as Foo;\n",
        "pub mod inner {\n",
        "    use crate::other::Foo;\n",
        "    use Foo::f as Foo;\n",
        "    pub fn run() { Foo(); }\n",
        "}\n",
    );

    // Act
    let d_std_ext = extract_rust_deps(r1_std_external, "run");
    let d_std_inline = extract_rust_deps(r1_std_inline_mod, "run");
    let d_ext_mod = extract_rust_deps(r1_ext_external, "inner.run");
    let d_ext_blk = extract_rust_deps(r1_ext_external, "run_block");
    let d_ext_inline = extract_rust_deps(r1_ext_inline_mod, "inner.run");

    // Assert
    assert!(
        d_std_ext.contains("call:crate::other::std::f")
            && d_std_ext.contains("import:crate::other::std::f")
            && d_std_ext.contains("call:std::f")
            && d_std_ext.contains("import:std::f"),
        "r1_std_external missing expected deps: {d_std_ext:?}"
    );
    assert_eq!(
        d_std_inline,
        "call:crate::other::std::f\nimport:crate::other::std::f"
    );
    for d in [&d_ext_mod, &d_ext_blk] {
        assert!(
            d.contains("call:crate::other::Foo::f")
                && d.contains("import:crate::other::Foo::f")
                && d.contains("call:core::f")
                && d.contains("import:core::f"),
            "r1_ext_external missing expected deps: {d:?}"
        );
    }
    assert_eq!(
        d_ext_inline,
        "call:crate::other::Foo::f\nimport:crate::other::Foo::f"
    );
}

#[test]
fn test_rust_pass43_explicit_non_self_external_use_shadowing_super_glob() {
    // Arrange (Pass 43 #13): explicit `use crate::other::Foo;` alongside `use super::*;`
    let r1_sup_external = concat!(
        "mod Foo { pub fn wrong() {} }\n",
        "pub mod sub {\n",
        "    use super::*;\n",
        "    use crate::other::Foo;\n",
        "    use Foo::right as Foo;\n",
        "    pub fn run() { Foo(); }\n",
        "}\n",
    );
    let r1_sup_parent_use = concat!(
        "use crate::fallback::Foo;\n",
        "pub mod sub {\n",
        "    use super::*;\n",
        "    use crate::other::Foo;\n",
        "    use Foo::right as Foo;\n",
        "    pub fn run() { Foo(); }\n",
        "}\n",
    );
    let r1_sup_inline_mod = concat!(
        "mod other { pub mod Foo { pub fn right() {} } }\n",
        "mod Foo { pub fn wrong() {} }\n",
        "pub mod sub {\n",
        "    use super::*;\n",
        "    use crate::other::Foo;\n",
        "    use Foo::right as Foo;\n",
        "    pub fn run() { Foo(); }\n",
        "}\n",
    );

    // Act
    let d_sup_ext = extract_rust_deps(r1_sup_external, "sub.run");
    let d_sup_parent = extract_rust_deps(r1_sup_parent_use, "sub.run");
    let d_sup_inline = extract_rust_deps(r1_sup_inline_mod, "sub.run");

    // Assert
    assert!(
        d_sup_ext.contains("call:crate::other::Foo::right")
            && d_sup_ext.contains("import:crate::other::Foo::right")
            && !d_sup_ext.contains("wrong"),
        "r1_sup_external unexpected deps: {d_sup_ext:?}"
    );
    assert!(
        d_sup_parent.contains("call:crate::other::Foo::right")
            && d_sup_parent.contains("call:crate::fallback::Foo::right"),
        "r1_sup_parent_use missing expected deps: {d_sup_parent:?}"
    );
    assert_eq!(
        d_sup_inline,
        "call:crate::other::Foo::right\nimport:crate::other::Foo::right"
    );
}

#[test]
fn test_rust_pass44_non_self_ambiguous_use_preserves_type_fallback_and_frame_rel_path() {
    // Arrange (Pass 44 #11 + r3f2): non-self-prefixed Type paths through ambiguous external `use`
    // targets must retain std/extern-prelude/inherited glob fallbacks, and local-item glob fallback
    // must render frame-relative paths (`super::Foo::right`) rather than bare `Foo::right`.
    let extern_prelude_std = concat!(
        "mod other;\n",
        "use crate::other::std;\n",
        "pub fn run() -> usize { std::mem::size_of::<u8>() }\n",
    );
    let extern_crate_direct = concat!(
        "extern crate std as Foo;\n",
        "mod other;\n",
        "pub mod inner {\n",
        "    use crate::other::Foo;\n",
        "    pub fn run() -> usize { Foo::mem::size_of::<u8>() }\n",
        "}\n",
    );
    let extern_crate_alias = concat!(
        "extern crate std as Foo;\n",
        "mod other;\n",
        "pub mod inner {\n",
        "    use crate::other::Foo;\n",
        "    use Foo::mem as Bar;\n",
        "    pub fn run() -> usize { Bar::size_of::<u8>() }\n",
        "}\n",
    );
    let super_glob_parent_use = concat!(
        "mod fallback { pub mod Foo { pub fn right() -> usize { 1 } } }\n",
        "use crate::fallback::Foo;\n",
        "mod other;\n",
        "pub mod inner {\n",
        "    use super::*;\n",
        "    use crate::other::Foo;\n",
        "    pub fn run() -> usize { Foo::right() }\n",
        "}\n",
    );
    let super_glob_local_mod = concat!(
        "mod Foo { pub fn right() -> usize { 1 } }\n",
        "mod other;\n",
        "pub mod inner {\n",
        "    use super::*;\n",
        "    use crate::other::Foo;\n",
        "    pub fn run() -> usize { Foo::right() }\n",
        "}\n",
    );

    // Act
    let deps_std = extract_rust_deps(extern_prelude_std, "run");
    let deps_ext_direct = extract_rust_deps(extern_crate_direct, "inner.run");
    let deps_ext_alias = extract_rust_deps(extern_crate_alias, "inner.run");
    let deps_parent_use = extract_rust_deps(super_glob_parent_use, "inner.run");
    let deps_local_mod = extract_rust_deps(super_glob_local_mod, "inner.run");

    // Assert
    assert!(
        deps_std.contains("call:crate::other::std::mem::size_of")
            && deps_std.contains("call:std::mem::size_of"),
        "r3a_std dropped std fallback: {deps_std:?}"
    );
    assert!(
        deps_ext_direct.contains("call:crate::other::Foo::mem::size_of")
            && deps_ext_direct.contains("call:std::mem::size_of"),
        "r3d dropped extern crate fallback: {deps_ext_direct:?}"
    );
    assert!(
        deps_ext_alias.contains("call:crate::other::Foo::mem::size_of")
            && deps_ext_alias.contains("call:std::mem::size_of"),
        "r3n dropped extern crate fallback through alias: {deps_ext_alias:?}"
    );
    assert!(
        deps_parent_use.contains("call:crate::other::Foo::right")
            && deps_parent_use.contains("call:crate::fallback::Foo::right"),
        "r3a2 dropped super glob fallback: {deps_parent_use:?}"
    );
    assert!(
        deps_local_mod.contains("call:crate::other::Foo::right")
            && deps_local_mod.contains("call:super::Foo::right")
            && deps_local_mod.contains("import:crate::other::Foo")
            && !deps_local_mod.contains("import:super::Foo"),
        "r3f2 should render super::Foo::right without spurious import:super::Foo: {deps_local_mod:?}"
    );
}

#[test]
fn test_rust_pass45_h12_self_prefixed_value_use_preserves_type_fallback() {
    // Arrange (#12)
    let std_drop_src = concat!(
        "use std::mem::drop as std;\n",
        "pub fn run() -> usize { std::mem::size_of::<u8>() }\n",
    );
    let extern_alias_src = concat!(
        "extern crate core as c;\n",
        "use c::mem::drop as c;\n",
        "pub fn run() -> usize { c::mem::size_of::<u8>() }\n",
    );
    let super_glob_src = concat!(
        "mod Foo {\n",
        "    pub fn f() {}\n",
        "    pub fn g() {}\n",
        "}\n",
        "mod sub {\n",
        "    use super::*;\n",
        "    use Foo::f as Foo;\n",
        "    pub fn run() { Foo::g(); }\n",
        "}\n",
    );

    // Act
    let d_std = extract_rust_deps(std_drop_src, "run");
    let d_core = extract_rust_deps(extern_alias_src, "run");
    let d_super = extract_rust_deps(super_glob_src, "sub.run");

    // Assert
    assert!(
        d_std.contains("call:std::mem::size_of") && d_std.contains("import:std"),
        "dropped std Type fallback: {d_std:?}"
    );
    assert!(
        d_core.contains("call:core::mem::size_of") && d_core.contains("import:core"),
        "dropped core extern Type fallback: {d_core:?}"
    );
    assert!(
        d_super.contains("call:super::Foo::g") && !d_super.contains("import:super::Foo"),
        "dropped super Foo Type call or leaked spurious import:super::Foo: {d_super:?}"
    );
}

#[test]
fn test_rust_pass45_h13_aliased_external_glob_canonicalizes_and_drifts() {
    // Arrange (#13)
    let root_v1 = concat!(
        "use v1::sub as my_alias;\n",
        "use my_alias::*;\n",
        "pub fn run() { helper(); }\n",
    );
    let root_v2 = concat!(
        "use v2::sub as my_alias;\n",
        "use my_alias::*;\n",
        "pub fn run() { helper(); }\n",
    );
    let block_glob = concat!(
        "use v1::sub as my_alias;\n",
        "pub fn run() {\n",
        "    use my_alias::*;\n",
        "    helper();\n",
        "}\n",
    );
    let block_v2 = concat!(
        "use v2::sub as my_alias;\n",
        "pub fn run() {\n",
        "    use my_alias::*;\n",
        "    helper();\n",
        "}\n",
    );
    let super_glob = concat!(
        "use v1::sub as my_alias;\n",
        "mod inner {\n",
        "    use super::my_alias::*;\n",
        "    pub fn run() { helper(); }\n",
        "}\n",
    );
    let inherited_super_glob = concat!(
        "use v1::sub as my_alias;\n",
        "mod inner {\n",
        "    use super::*;\n",
        "    use my_alias::*;\n",
        "    pub fn run() { helper(); }\n",
        "}\n",
    );

    // Act
    let d_root_v1 = extract_rust_deps(root_v1, "run");
    let d_root_v2 = extract_rust_deps(root_v2, "run");
    let d_block_v1 = extract_rust_deps(block_glob, "run");
    let d_block_v2 = extract_rust_deps(block_v2, "run");
    let d_super = extract_rust_deps(super_glob, "inner.run");
    let d_inherited = extract_rust_deps(inherited_super_glob, "inner.run");

    // Assert
    for (label, deps) in [
        ("root", &d_root_v1),
        ("super", &d_super),
        ("inherited_super", &d_inherited),
    ] {
        assert!(
            deps.contains("import:v1::sub::*") && !deps.contains("my_alias::*"),
            "{label} failed to canonicalize aliased external glob: {deps:?}"
        );
    }
    assert!(
        d_root_v2.contains("import:v2::sub::*") && d_root_v1 != d_root_v2,
        "v1->v2 change did not drift aliased glob: v1={d_root_v1:?}, v2={d_root_v2:?}"
    );
    assert!(
        d_block_v1.contains("import:v1::sub::*")
            && d_block_v2.contains("import:v2::sub::*")
            && d_block_v1 != d_block_v2,
        "block glob failed to canonicalize/drift: v1={d_block_v1:?}, v2={d_block_v2:?}"
    );
}

#[test]
fn test_rust_pass47_type_fallback_preserves_outer_depth_under_generic_param_shadow() {
    // Arrange (#19): outer `use ext::T`, `extern crate std as foo`, and std prelude `std` keep
    // their true outer depth when mixed with inner `use other_val::*` inside a generic fn,
    // so `<T>` / `<foo>` / `<std>` still shadow the outer fallback while unshadowed `f` keeps it.
    let src = concat!(
        "use ext::T;\n",
        "extern crate std as foo;\n",
        "pub fn fn_ty_param<T>() {\n",
        "    use other_val::T;\n",
        "    let _v: T = todo!();\n",
        "}\n",
        "pub fn f_ext<foo>() {\n",
        "    use other_val::foo;\n",
        "    let _v: foo = todo!();\n",
        "}\n",
        "pub fn f_std<std>() {\n",
        "    use other_val::std;\n",
        "    let _v: std = todo!();\n",
        "}\n",
        "pub mod inner {\n",
        "    pub fn f_ext<foo>() {\n",
        "        use other_val::foo;\n",
        "        let _v: foo = todo!();\n",
        "    }\n",
        "    pub fn f_std<std>() {\n",
        "        use other_val::std;\n",
        "        let _v: std = todo!();\n",
        "    }\n",
        "}\n",
        "pub fn f_scoped<T>() {\n",
        "    use other_val::T;\n",
        "    T::assoc();\n",
        "}\n",
        "pub fn f_unshadowed() {\n",
        "    use other_val::T;\n",
        "    let _v: T = todo!();\n",
        "}\n",
        "pub fn f_unshadowed_ext() {\n",
        "    use other_val::foo;\n",
        "    let _v: foo = todo!();\n",
        "}\n",
    );

    // Act & Assert: shadowed cases emit NO spurious outer imports
    let d_ty = extract_rust_deps(src, "fn_ty_param");
    assert!(
        d_ty.contains("import:other_val::T") && !d_ty.contains("import:ext::T"),
        "fn_ty_param emitted spurious outer import: {d_ty:?}"
    );
    for sel in ["f_ext", "f_std", "inner.f_ext", "inner.f_std"] {
        let deps = extract_rust_deps(src, sel);
        assert!(
            !deps.contains("import:std"),
            "{sel} emitted spurious import:std: {deps:?}"
        );
    }
    let d_scoped = extract_rust_deps(src, "f_scoped");
    assert!(
        !d_scoped.contains("ext::T"),
        "f_scoped leaked shadowed ext::T: {d_scoped:?}"
    );

    // Act & Assert: unshadowed functions still retain both inner and outer fallback imports
    let d_unsh = extract_rust_deps(src, "f_unshadowed");
    assert!(
        d_unsh.contains("import:other_val::T") && d_unsh.contains("import:ext::T"),
        "f_unshadowed dropped genuine outer ext::T: {d_unsh:?}"
    );
    let d_unsh_ext = extract_rust_deps(src, "f_unshadowed_ext");
    assert!(
        d_unsh_ext.contains("import:other_val::foo") && d_unsh_ext.contains("import:std"),
        "f_unshadowed_ext dropped genuine outer std: {d_unsh_ext:?}"
    );
}

#[test]
fn test_rust_pass48_cross_ns_inner_use_preserves_outer_value_and_macro_imports() {
    // Arrange (#23): unclassifiable external inner `use` must fall back to outer Value/Macro
    // targets with per-target depth intact, while provably matching local items still shadow.
    let src = concat!(
        "mod m { pub fn local_fn() {} }\n",
        "use std::fmt::Write as _;\n",
        "use std::write;\n",
        "use std::ptr::write as ptr_write;\n",
        "pub fn macro_in_block(s: &mut String) {\n",
        "    use std::ptr::write;\n",
        "    let _ = write!(s, \"hi\");\n",
        "}\n",
        "pub mod val_mod {\n",
        "    use std::ptr::write;\n",
        "    pub fn in_block() -> unsafe fn(*mut u8, u8) {\n",
        "        use std::io::Write as write;\n",
        "        write\n",
        "    }\n",
        "    pub fn local_fn_shadows() {\n",
        "        fn write() {}\n",
        "        use std::io::Write as write;\n",
        "        write();\n",
        "    }\n",
        "    pub fn inline_val_use_shadows() {\n",
        "        use crate::m::local_fn as write;\n",
        "        write();\n",
        "    }\n",
        "}\n",
        "pub mod mac_super_glob {\n",
        "    use super::*;\n",
        "    pub fn run(s: &mut String) {\n",
        "        use std::ptr::write;\n",
        "        let _ = write!(s, \"hi\");\n",
        "    }\n",
        "    pub fn macro_rules_shadows() {\n",
        "        macro_rules! write { ($($t:tt)*) => {}; }\n",
        "        use std::ptr::write;\n",
        "        write!(\"hi\");\n",
        "    }\n",
        "}\n",
        "pub fn unused_alias_control() -> unsafe fn(*mut u8, u8) { ptr_write }\n",
    );

    // Act & Assert
    let d_mac = extract_rust_deps(src, "macro_in_block");
    assert!(
        d_mac.contains("call:std::write!") && d_mac.contains("import:std::write"),
        "#23 macro_in_block dropped std::write: {d_mac:?}"
    );
    let d_val = extract_rust_deps(src, "val_mod.in_block");
    assert!(
        d_val.contains("import:std::ptr::write"),
        "#23 val_mod.in_block dropped std::ptr::write: {d_val:?}"
    );
    let d_mac_glob = extract_rust_deps(src, "mac_super_glob.run");
    assert!(
        d_mac_glob.contains("call:std::write!") && d_mac_glob.contains("import:std::write"),
        "#23 mac_super_glob.run dropped std::write: {d_mac_glob:?}"
    );
    let d_local_fn = extract_rust_deps(src, "val_mod.local_fn_shadows");
    assert!(
        !d_local_fn.contains("std::ptr::write"),
        "#23 local fn write() failed to shadow outer use: {d_local_fn:?}"
    );
    let d_inline_val = extract_rust_deps(src, "val_mod.inline_val_use_shadows");
    assert_eq!(
        d_inline_val,
        "call:crate::m::local_fn\nimport:crate::m::local_fn"
    );
    let d_mac_rule = extract_rust_deps(src, "mac_super_glob.macro_rules_shadows");
    assert!(
        !d_mac_rule.contains("std::write"),
        "#23 inner macro_rules! failed to shadow outer use: {d_mac_rule:?}"
    );
}

#[test]
fn test_rust_pass48_self_prefixed_macro_reimport_preserves_multi_ns_inline_value_binding() {
    // Arrange (#27): both declaration orders of `use crate::a6::foo; use self::foo::my_mac as foo;`
    let forward = concat!(
        "#[macro_export] macro_rules! exported_mac { () => { 1 }; }\n",
        "mod a6 {\n",
        "    pub mod foo { pub use crate::exported_mac as my_mac; }\n",
        "    pub fn foo() -> i32 { 42 }\n",
        "}\n",
        "mod c10 {\n",
        "    use crate::a6::foo;\n",
        "    use self::foo::my_mac as foo;\n",
        "    pub fn call_val() -> i32 { foo() }\n",
        "    pub fn call_mac() -> i32 { foo!() }\n",
        "}\n",
    );
    let reversed = concat!(
        "#[macro_export] macro_rules! exported_mac { () => { 1 }; }\n",
        "mod a6 {\n",
        "    pub mod foo { pub use crate::exported_mac as my_mac; }\n",
        "    pub fn foo() -> i32 { 42 }\n",
        "}\n",
        "mod c10 {\n",
        "    use self::foo::my_mac as foo;\n",
        "    use crate::a6::foo;\n",
        "    pub fn call_val() -> i32 { foo() }\n",
        "    pub fn call_mac() -> i32 { foo!() }\n",
        "}\n",
    );

    // Act & Assert
    for (label, src) in [("forward", forward), ("reversed", reversed)] {
        assert_eq!(
            extract_rust_deps(src, "c10.call_val"),
            "call:crate::a6::foo\nimport:crate::a6::foo",
            "{label} call_val"
        );
        let d_mac = extract_rust_deps(src, "c10.call_mac");
        assert!(
            d_mac.contains("call:crate::a6::foo::my_mac!")
                && d_mac.contains("import:crate::a6::foo::my_mac"),
            "{label} call_mac missing my_mac: {d_mac:?}"
        );
    }
}

#[test]
fn test_rust_pass49_cross_ns_fallback_suppresses_spurious_import_for_local_items() {
    // Arrange (Pass 49 #13): same-file items reached via cross-ns fallback must emit `call:`
    // at call sites and never spurious `import:<local>` / `import:super::<local>`, while
    // external cross-ns fallback still retains its external `import:`.
    let src = concat!(
        "fn local_fn() {}\n",
        "fn root_fn() {}\n",
        "struct LocalType;\n",
        "use std::ptr::write;\n",
        "pub fn outer() {\n",
        "    use ext::Thing as local_fn;\n",
        "    local_fn();\n",
        "}\n",
        "pub mod sub {\n",
        "    use super::*;\n",
        "    pub fn calls_fallback() {\n",
        "        use ext::Thing as root_fn;\n",
        "        root_fn();\n",
        "    }\n",
        "}\n",
        "pub fn block_local_fn() {\n",
        "    fn helper() {}\n",
        "    {\n",
        "        use ext::Thing as helper;\n",
        "        helper();\n",
        "    }\n",
        "}\n",
        "pub fn local_type_fallback() {\n",
        "    use ext::val as LocalType;\n",
        "    let _: Option<LocalType> = None;\n",
        "}\n",
        "pub fn external_fallback() -> unsafe fn(*mut u8, u8) {\n",
        "    use std::io::Write as write;\n",
        "    write\n",
        "}\n",
    );

    // Act & Assert
    assert_eq!(
        extract_rust_deps(src, "outer"),
        "call:ext::Thing\ncall:local_fn\nimport:ext::Thing"
    );
    assert_eq!(
        extract_rust_deps(src, "sub.calls_fallback"),
        "call:ext::Thing\ncall:super::root_fn\nimport:ext::Thing"
    );
    assert_eq!(
        extract_rust_deps(src, "block_local_fn"),
        "call:ext::Thing\ncall:helper\nimport:ext::Thing"
    );
    assert_eq!(
        extract_rust_deps(src, "local_type_fallback"),
        "import:ext::val"
    );
    let ext_deps = extract_rust_deps(src, "external_fallback");
    assert!(
        ext_deps.contains("import:std::ptr::write") && ext_deps.contains("import:std::io::Write"),
        "external cross-ns fallback dropped import: {ext_deps:?}"
    );
}
