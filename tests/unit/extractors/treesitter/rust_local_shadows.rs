use super::*;
use crate::extractors::languages::{LanguageId, parse_source};

#[test]
fn collects_rust_pattern_bindings_for_irrefutable_and_refutable_patterns() {
    let src = "fn f() { let (foo, S { bar, baz: mut qux }) = x; if let Some(val) = opt {} if let MyConst = y {} }";
    let tree = parse_source(LanguageId::Rust, src).unwrap();
    let body = tree
        .root_node()
        .named_child(0)
        .unwrap()
        .child_by_field_name("body")
        .unwrap();

    let let_decl = body.named_child(0).unwrap();
    let mut let_names = Vec::new();
    collect_rust_pattern_names(
        let_decl.child_by_field_name("pattern").unwrap(),
        src.as_bytes(),
        true,
        &mut let_names,
    );
    assert!(let_names.contains(&"foo".to_owned()));
    assert!(let_names.contains(&"bar".to_owned()));
    assert!(let_names.contains(&"qux".to_owned()));
    assert!(!let_names.contains(&"S".to_owned()));

    let if_some = body.named_child(1).unwrap().named_child(0).unwrap();
    let cond1 = if_some.child_by_field_name("condition").unwrap();
    let mut refut1 = Vec::new();
    collect_rust_pattern_names(
        cond1.child_by_field_name("pattern").unwrap(),
        src.as_bytes(),
        false,
        &mut refut1,
    );
    assert!(refut1.contains(&"val".to_owned()));
    assert!(!refut1.contains(&"Some".to_owned()));

    let if_const = body.named_child(2).unwrap().named_child(0).unwrap();
    let cond2 = if_const.child_by_field_name("condition").unwrap();
    let mut refut2 = Vec::new();
    collect_rust_pattern_names(
        cond2.child_by_field_name("pattern").unwrap(),
        src.as_bytes(),
        false,
        &mut refut2,
    );
    assert!(!refut2.contains(&"MyConst".to_owned()));
}

#[test]
fn test_rust_local_bindings_and_generics_shadow_imports_respecting_namespaces() {
    // Arrange (Pass 36 #17b)
    use crate::extractors::treesitter::{ParsedSource, extract_from_tree_cached};
    use crate::models::SliceKind;

    let src = concat!(
        "use external_crate::{foo, T, N};\n",
        "pub fn shadowed_param(foo: fn()) { foo(); }\n",
        "pub fn shadowed_let() { let foo = || {}; foo(); }\n",
        "pub fn self_init() { let foo = foo(); foo(); }\n",
        "pub fn block_scoped() { { let foo = || {}; foo(); } foo(); }\n",
        "pub fn closure_shadow() { let c = |foo: fn()| foo(); c(|| {}); }\n",
        "pub fn for_shadow(xs: Vec<fn()>) { for foo in xs { foo(); } }\n",
        "pub fn if_let_else(opt: Option<fn()>) { if let Some(foo) = opt { foo(); } else { foo(); } }\n",
        "pub fn match_shadow(opt: Option<fn()>) { match opt { Some(foo) => foo(), None => {} } }\n",
        "pub fn generic_t<T>(x: T) -> T { x }\n",
        "pub fn generic_t_assoc<T: Default>() -> T { T::default() }\n",
        "pub fn const_generic<const N: usize>() -> usize { N }\n",
        "pub fn val_does_not_shadow_mod() { let foo = 1; foo::bar(); }\n",
        "pub fn val_does_not_shadow_macro() { let foo = 1; foo!(); }\n",
        "pub fn nested_fn_isolated(foo: fn()) { fn inner() { foo(); } inner(); }\n",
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

    // Assert: params, let, closure, for, match, generics shadow imports
    assert_eq!(deps("shadowed_param"), "call:foo");
    assert_eq!(deps("shadowed_let"), "call:foo");
    assert_eq!(deps("for_shadow"), "call:foo");
    assert_eq!(deps("match_shadow"), "call:foo");
    assert_eq!(deps("generic_t"), "");
    assert_eq!(deps("generic_t_assoc"), "call:T::default");
    assert_eq!(deps("const_generic"), "");
    assert!(!deps("closure_shadow").contains("external_crate::foo"));

    // Assert: RHS of `let foo = foo()`, post-block, `else` branch, module path, macro, and nested fn still resolve external import
    let si = deps("self_init");
    assert!(si.contains("call:external_crate::foo"), "{si}");
    assert!(si.contains("call:foo"), "{si}");
    assert!(deps("block_scoped").contains("call:external_crate::foo"));
    assert!(deps("if_let_else").contains("call:external_crate::foo"));
    assert!(deps("val_does_not_shadow_mod").contains("call:external_crate::foo::bar"));
    assert!(deps("val_does_not_shadow_macro").contains("call:external_crate::foo!"));
    assert!(deps("nested_fn_isolated").contains("call:external_crate::foo"));
}

#[test]
fn test_rust_param_body_use_glob_depth_namespaces_lexical_macro_self_and_raw_idents() {
    // Arrange (Pass 37 #10, #11, #12, #27, #28)
    use crate::extractors::treesitter::{ParsedSource, extract_from_tree_cached};
    use crate::models::SliceKind;

    let src = concat!(
        "use external_crate::{foo, json, mac, fmt, T, r#raw_fn};\n",
        "use external_crate::bar::self;\n",
        "use external_crate::bar::self as baz;\n",
        "pub fn param_body_use(foo: fn()) { use other_crate::foo; foo(); }\n",
        "pub mod r7 { pub fn f() { let foo = || {}; { use super::*; foo(); } } }\n",
        "pub fn fn_vs_macro() -> i32 { fn json() -> i32 { 0 } json!() }\n",
        "pub fn lexical_macro() -> i32 { let a = mac!(); macro_rules! mac { () => { 2 }; } let b = mac!(); a + b }\n",
        "pub fn const_vs_mod() { const fmt: i32 = 1; fmt::show(); let _ = fmt; }\n",
        "pub fn braced_struct_vs_val() { struct foo {} foo(); }\n",
        "pub fn fn_vs_type(x: T) { fn T() {} let _ = x; T(); }\n",
        "pub fn self_use() { bar::run(); }\n",
        "pub fn self_alias() { baz::run(); }\n",
        "pub fn raw_call() { raw_fn(); }\n",
        "pub fn raw_call_r() { r#raw_fn(); }\n",
        "pub fn raw_param_shadow(r#raw_fn: fn()) { raw_fn(); }\n",
        "pub fn param_raw_call_shadow(raw_fn: fn()) { r#raw_fn(); }\n",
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

    // Assert (#10): body `use` shadows fn param
    assert_eq!(
        deps("param_body_use"),
        "call:other_crate::foo\nimport:other_crate::foo"
    );

    // Assert (#11): inner-block `use super::*` beats outer `let foo`
    assert_eq!(
        deps("r7.f"),
        "call:external_crate::foo\nimport:external_crate::foo\nimport:super::*"
    );

    // Assert (#12): distinct Rust value/type/macro namespaces & lexical `macro_rules!`
    assert_eq!(
        deps("fn_vs_macro"),
        "call:external_crate::json!\nimport:external_crate::json"
    );
    let lex_mac = deps("lexical_macro");
    assert!(lex_mac.contains("call:external_crate::mac!"), "{lex_mac}");
    assert!(lex_mac.contains("import:external_crate::mac"), "{lex_mac}");
    assert!(lex_mac.contains("call:mac!"), "{lex_mac}");
    let cvm = deps("const_vs_mod");
    assert!(cvm.contains("call:external_crate::fmt::show"), "{cvm}");
    assert!(cvm.contains("import:external_crate::fmt"), "{cvm}");
    let bsv = deps("braced_struct_vs_val");
    assert!(bsv.contains("call:external_crate::foo"), "{bsv}");
    assert!(bsv.contains("import:external_crate::foo"), "{bsv}");
    let fvt = deps("fn_vs_type");
    assert!(fvt.contains("import:external_crate::T"), "{fvt}");
    assert!(fvt.contains("call:T"), "{fvt}");
    assert!(!fvt.contains("call:external_crate::T"), "{fvt}");

    // Assert (#27): trailing `::self` in `use` trees
    assert_eq!(
        deps("self_use"),
        "call:external_crate::bar::run\nimport:external_crate::bar"
    );
    assert_eq!(
        deps("self_alias"),
        "call:external_crate::bar::run\nimport:external_crate::bar"
    );

    // Assert (#28): `r#` raw identifier normalization across imports, calls, and params
    assert_eq!(
        deps("raw_call"),
        "call:external_crate::raw_fn\nimport:external_crate::raw_fn"
    );
    assert_eq!(
        deps("raw_call_r"),
        "call:external_crate::raw_fn\nimport:external_crate::raw_fn"
    );
    assert!(!deps("raw_param_shadow").contains("external_crate::raw_fn"));
    assert!(!deps("param_raw_call_shadow").contains("external_crate::raw_fn"));
}

#[test]
fn test_rust_pass38_raw_uppercase_pattern_const_and_gat_associated_type_params() {
    // Arrange (Pass 38 #5 & #14)
    use crate::extractors::treesitter::{ParsedSource, extract_from_tree_cached};
    use crate::models::SliceKind;

    let src = concat!(
        "use ext::{r#Foo, T};\n",
        "pub fn raw_match(x: i32) -> i32 { match x { r#Foo => 1, _ => 2 } }\n",
        "pub trait Gat { type Item<T>: From<T>; }\n",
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

    // Assert (#5): `r#Foo` is uppercase -> constant reference, not refutable binding
    assert_eq!(deps("raw_match"), "import:ext::Foo");

    // Assert (#14): GAT `type Item<T>` shadows `ext::T`
    assert_eq!(deps("Gat"), "");
    assert_eq!(deps("Gat.Item"), "");
}

#[test]
fn test_rust_const_generics_and_local_const_items_in_type_arguments() {
    // Arrange (Pass 39 #13)
    use crate::extractors::treesitter::{ParsedSource, extract_from_tree_cached};
    use crate::models::SliceKind;

    let src_named = concat!(
        "use ext::{N, T, M};\n",
        "pub struct Arr<const K: usize>([u8; K]);\n",
        "fn helper<const K: usize>() {}\n",
        "const M: usize = 4;\n",
        "pub fn param_const<const N: usize>(_x: Arr<N>) { helper::<N>(); }\n",
        "pub fn item_const(_x: Arr<M>) { helper::<M>(); }\n",
        "pub fn block_const() { const N: usize = 8; let _: Arr<N>; helper::<N>(); }\n",
        "pub fn imported_const(_x: Arr<N>) { helper::<N>(); }\n",
        "pub fn fn_does_not_shadow_type_arg() { fn T() {} let _: Vec<T>; T(); }\n",
    );
    let src_glob = concat!(
        "use ext::*;\n",
        "pub struct Arr<const K: usize>([u8; K]);\n",
        "fn helper<const K: usize>() {}\n",
        "const M: usize = 4;\n",
        "pub fn param_const<const N: usize>(_x: Arr<N>) { helper::<N>(); }\n",
        "pub fn item_const(_x: Arr<M>) { helper::<M>(); }\n",
    );
    let parsed_named = ParsedSource::new(
        LanguageId::Rust,
        src_named.to_owned(),
        parse_source(LanguageId::Rust, src_named).unwrap(),
    );
    let parsed_glob = ParsedSource::new(
        LanguageId::Rust,
        src_glob.to_owned(),
        parse_source(LanguageId::Rust, src_glob).unwrap(),
    );
    let deps_named = |sel: &str| {
        extract_from_tree_cached(&parsed_named, Some(sel), SliceKind::Deps, sel)
            .unwrap()
            .canonical
    };
    let deps_glob = |sel: &str| {
        extract_from_tree_cached(&parsed_glob, Some(sel), SliceKind::Deps, sel)
            .unwrap()
            .canonical
    };

    // Assert (Pass 42 #5): in Rust, Type namespace strictly takes precedence over Value/Const
    // in generic arguments (`Vec<T>` resolves imported Type `T` even when `const T` or
    // `<const T: usize>` is in scope), while unresolved const generic args still suppress globs.
    assert_eq!(deps_named("param_const"), "call:helper\nimport:ext::N");
    assert_eq!(deps_named("item_const"), "call:helper\nimport:ext::M");
    assert_eq!(deps_named("block_const"), "call:helper\nimport:ext::N");
    assert_eq!(deps_glob("param_const"), "call:helper");
    assert_eq!(deps_glob("item_const"), "call:helper");

    // Control: genuinely imported N and Vec<T> (with only local fn T) still emit imports
    assert_eq!(deps_named("imported_const"), "call:helper\nimport:ext::N");
    assert_eq!(
        deps_named("fn_does_not_shadow_type_arg"),
        "call:T\nimport:ext::T"
    );
}

#[test]
fn test_rust_pass42_type_generic_arg_beats_const_item_and_const_param_while_type_param_shadows() {
    // Arrange (Pass 42 #5): verified against `rustc --edition 2021`
    use crate::extractors::treesitter::{ParsedSource, extract_from_tree_cached};
    use crate::models::SliceKind;

    let src = concat!(
        "mod ext_t { pub type T = u8; }\n",
        "use ext_t::T;\n",
        "use glob_pkg::*;\n",
        "pub const T: usize = 4;\n",
        "pub const N: usize = 4;\n",
        "pub struct Arr<const K: usize>([u8; K]);\n",
        "pub fn make_vec_item_const() -> Vec<T> { Vec::new() }\n",
        "pub fn make_vec_param_const<const T: usize>() -> Vec<T> { Vec::new() }\n",
        "pub fn make_vec_block_const() -> Vec<T> { const T: usize = 8; Vec::new() }\n",
        "pub fn make_vec_type_param<T>() -> Vec<T> { Vec::new() }\n",
        "pub fn arr_const_suppresses_glob(_: Arr<N>) {}\n",
        "pub fn arr_param_suppresses_glob<const K: usize>(_: Arr<K>) {}\n",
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
        deps("make_vec_item_const"),
        "call:Vec::new\nimport:ext_t::T"
    );
    assert_eq!(
        deps("make_vec_param_const"),
        "call:Vec::new\nimport:ext_t::T"
    );
    assert_eq!(
        deps("make_vec_block_const"),
        "call:Vec::new\nimport:ext_t::T"
    );
    assert_eq!(deps("make_vec_type_param"), "call:Vec::new");
    assert_eq!(deps("arr_const_suppresses_glob"), "");
    assert_eq!(deps("arr_param_suppresses_glob"), "");
}

#[test]
fn test_rust_pass42_underscore_prefixed_refutable_pattern_bindings_shadow_and_skip_globs() {
    // Arrange (Pass 42 #26): `_x` / `__unused` in refutable patterns are local bindings, while
    // uppercase `_FOO` / `FOO` remain constant references.
    use crate::extractors::treesitter::{ParsedSource, extract_from_tree_cached};
    use crate::models::SliceKind;

    let src = concat!(
        "use crate::other::{_x, __v, _FOO, FOO};\n",
        "use crate::glob_pkg::*;\n",
        "pub fn if_let_bind(o: Option<i32>) -> i32 { if let Some(_x) = o { _x } else { 0 } }\n",
        "pub fn if_let_unused(o: Option<i32>) -> bool { if let Some(_unused) = o { true } else { false } }\n",
        "pub fn match_bind(o: Option<i32>) -> i32 { match o { Some(__v) => __v, None => 0 } }\n",
        "pub fn while_let_bind(mut o: Option<i32>) { while let Some(_x) = o { let _ = _x; o = None; } }\n",
        "pub fn let_else_bind(o: Option<i32>) -> i32 { let Some(_x) = o else { return 0; }; _x }\n",
        "pub fn match_upper_consts(x: i32) -> i32 { match x { _FOO => 1, FOO => 2, _ => 3 } }\n",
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
    assert_eq!(deps("if_let_bind"), "");
    assert_eq!(deps("if_let_unused"), "");
    assert_eq!(deps("match_bind"), "");
    assert_eq!(deps("while_let_bind"), "");
    assert_eq!(deps("let_else_bind"), "");
    assert_eq!(
        deps("match_upper_consts"),
        "import:crate::other::FOO\nimport:crate::other::_FOO"
    );
}

#[test]
fn test_rust_pass48_unit_struct_in_bare_irrefutable_patterns_emits_import_unless_mut_or_ref() {
    // Arrange (#26): bare uppercase `let`/`param`/`closure`/`for` patterns matching an explicit
    // Value import emit `import:`, while `mut`/`ref`, lowercase params, and unimported names
    // behave as local bindings without spuriously retaining globs.
    use crate::extractors::treesitter::{ParsedSource, extract_from_tree_cached};
    use crate::models::SliceKind;

    let src = concat!(
        "use std::marker::PhantomData;\n",
        "use dep::helper;\n",
        "pub fn via_let(p: std::marker::PhantomData<u8>) -> std::marker::PhantomData<u8> {\n",
        "    let PhantomData = p;\n",
        "    PhantomData\n",
        "}\n",
        "pub fn via_param(PhantomData: std::marker::PhantomData<u8>) -> std::marker::PhantomData<u8> {\n",
        "    PhantomData\n",
        "}\n",
        "pub fn via_closure(p: std::marker::PhantomData<u8>) -> std::marker::PhantomData<u8> {\n",
        "    let f = |PhantomData| PhantomData;\n",
        "    f(p)\n",
        "}\n",
        "pub fn via_for(xs: Vec<std::marker::PhantomData<u8>>) {\n",
        "    for PhantomData in xs { let _ = PhantomData; }\n",
        "}\n",
        "pub fn via_let_mut(p: std::marker::PhantomData<u8>) -> std::marker::PhantomData<u8> {\n",
        "    let mut PhantomData = p;\n",
        "    PhantomData\n",
        "}\n",
        "pub fn via_let_ref(p: &std::marker::PhantomData<u8>) -> &std::marker::PhantomData<u8> {\n",
        "    let ref PhantomData = *p;\n",
        "    PhantomData\n",
        "}\n",
        "pub fn via_param_mut(mut PhantomData: std::marker::PhantomData<u8>) -> std::marker::PhantomData<u8> {\n",
        "    PhantomData\n",
        "}\n",
        "pub fn via_closure_mut(p: std::marker::PhantomData<u8>) -> std::marker::PhantomData<u8> {\n",
        "    let f = |mut PhantomData| PhantomData;\n",
        "    f(p)\n",
        "}\n",
        "pub fn via_for_mut(xs: Vec<std::marker::PhantomData<u8>>) {\n",
        "    for mut PhantomData in xs { let _ = PhantomData; }\n",
        "}\n",
        "pub fn lowercase_param(helper: fn()) { helper(); }\n",
    );
    let glob_src = "use dep::*;\npub fn unresolved_upper(FOO: i32) -> i32 { FOO }\n";
    let parsed = ParsedSource::new(
        LanguageId::Rust,
        src.to_owned(),
        parse_source(LanguageId::Rust, src).unwrap(),
    );
    let glob_parsed = ParsedSource::new(
        LanguageId::Rust,
        glob_src.to_owned(),
        parse_source(LanguageId::Rust, glob_src).unwrap(),
    );
    let deps = |sel: &str| {
        extract_from_tree_cached(&parsed, Some(sel), SliceKind::Deps, sel)
            .unwrap()
            .canonical
    };
    let glob_deps = extract_from_tree_cached(
        &glob_parsed,
        Some("unresolved_upper"),
        SliceKind::Deps,
        "unresolved_upper",
    )
    .unwrap()
    .canonical;

    // Act & Assert
    for sel in ["via_let", "via_param", "via_for"] {
        assert_eq!(deps(sel), "import:std::marker::PhantomData", "{sel}");
    }
    assert_eq!(
        deps("via_closure"),
        "call:f\nimport:std::marker::PhantomData"
    );
    for sel in ["via_let_mut", "via_let_ref", "via_param_mut", "via_for_mut"] {
        assert_eq!(deps(sel), "", "{sel}");
    }
    assert_eq!(deps("via_closure_mut"), "call:f");
    assert_eq!(glob_deps, "");
    assert_eq!(deps("lowercase_param"), "call:helper");
}

#[test]
fn test_rust_pass49_unit_struct_in_irrefutable_compound_patterns_emits_imports() {
    use crate::extractors::treesitter::{ParsedSource, extract_from_tree_cached};
    use crate::models::SliceKind;

    // Arrange (Pass 49 #12): explicit Value import / local unit-struct / const inside irrefutable
    // compound patterns emits `import:` without shadowing, while `mut`/`ref`/`@`-LHS/shorthand/unimported
    // identifiers shadow locally without retaining globs.
    let src = concat!(
        "mod m { pub struct Unit; }\n",
        "mod s { pub struct S { pub a: super::m::Unit, pub b: i32 } pub struct U { pub Unit: i32 } }\n",
        "use m::Unit;\n",
        "use s::{S, U};\n",
        "use glob_pkg::*;\n",
        "pub struct LocalUnit;\n",
        "pub const LOCAL_CONST: i32 = 1;\n",
        "pub fn bare_param(Unit: Unit) -> Unit { Unit }\n",
        "pub fn bare_let(p: Unit) -> Unit { let Unit = p; Unit }\n",
        "pub fn tuple_param((Unit, x): (Unit, i32)) -> (Unit, i32) { (Unit, x) }\n",
        "pub fn tuple_let(p: (Unit, i32)) -> (Unit, i32) { let (Unit, x) = p; (Unit, x) }\n",
        "pub fn for_tuple(items: Vec<(Unit, i32)>) { for (Unit, x) in items { let _ = (Unit, x); } }\n",
        "pub fn closure_tuple(p: (Unit, i32)) -> i32 {\n",
        "    let f = |(Unit, x)| { let _ = Unit; x };\n",
        "    f(p)\n",
        "}\n",
        "pub fn slice_let(arr: [Unit; 2]) { let [Unit, _x] = arr; }\n",
        "pub fn ref_let(r: &Unit, rm: &mut Unit) { let &Unit = r; let &mut Unit = rm; }\n",
        "pub fn paren_let(u: Unit) { let (Unit) = u; }\n",
        "pub fn struct_let(v: S) { let S { a: Unit, b } = v; let _ = (Unit, b); }\n",
        "pub fn at_rhs_let(p: (Unit, i32)) { let (_u @ Unit, x) = p; let _ = x; }\n",
        "pub fn local_unit_and_const(p: (LocalUnit, i32)) {\n",
        "    let (LocalUnit, _x) = p;\n",
        "    let (LOCAL_CONST, _y) = (1, 2);\n",
        "    let _ = LocalUnit;\n",
        "}\n",
        "pub fn neg_mut_tuple(p: (i32, i32)) { let (mut Unit, _x) = p; let _ = Unit; }\n",
        "pub fn neg_ref_tuple(p: (i32, i32)) { let (ref Unit, _x) = p; let _ = Unit; }\n",
        "pub fn neg_at_lhs_tuple(p: (i32, i32)) { let (Unit @ _, _x) = p; let _ = Unit; }\n",
        "pub fn neg_shorthand_struct(u: U) { let U { Unit } = u; let _ = Unit; }\n",
        "pub fn neg_unimported_upper(p: (i32, i32)) -> i32 { let (UNIMPORTED, x) = p; UNIMPORTED + x }\n",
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

    // Act & Assert: positive compound patterns emit Unit import
    for sel in [
        "bare_param",
        "bare_let",
        "tuple_param",
        "tuple_let",
        "for_tuple",
        "slice_let",
        "ref_let",
        "paren_let",
        "at_rhs_let",
    ] {
        assert_eq!(deps(sel), "import:m::Unit", "{sel}");
    }
    assert_eq!(deps("closure_tuple"), "call:f\nimport:m::Unit");
    assert_eq!(deps("struct_let"), "import:m::Unit\nimport:s::S");

    // Local unit struct / const and negative binding controls emit no Unit import and no glob
    assert_eq!(deps("local_unit_and_const"), "");
    for sel in [
        "neg_mut_tuple",
        "neg_ref_tuple",
        "neg_at_lhs_tuple",
        "neg_unimported_upper",
    ] {
        assert_eq!(deps(sel), "", "{sel}");
    }
    assert_eq!(deps("neg_shorthand_struct"), "import:s::U");
}
