use crate::extractors::languages::{LanguageId, parse_source};
use crate::extractors::treesitter::{ParsedSource, extract_from_tree_cached};
use crate::models::SliceKind;

fn go_deps(src: &str, sel: Option<&str>) -> String {
    let parsed = ParsedSource::new(
        LanguageId::Go,
        src.to_owned(),
        parse_source(LanguageId::Go, src).unwrap(),
    );
    extract_from_tree_cached(&parsed, sel, SliceKind::Deps, sel.unwrap_or("file"))
        .unwrap()
        .canonical
}

#[test]
fn test_go_pass44_non_struct_named_composite_keys_retain_dot_imports() {
    // Arrange (Pass 44 #7): only literal `struct_type` or same-file types provably resolving
    // to `struct_type` suppress dot-imports on composite-literal keys.
    let src = concat!(
        "package p\n",
        "import . \"example.com/dot\"\n",
        "import \"example.com/other\"\n",
        "type MySlice []int\n",
        "type MyMap map[int]int\n",
        "type MyArr [4]int\n",
        "type MyAlias = MySlice\n",
        "type GenMap[K comparable, V any] map[K]V\n",
        "type Config struct{ Timeout int }\n",
        "type ConfigAlias = Config\n",
        "type GenStruct[T any] struct{ Timeout T }\n",
        "type UnresolvedExternalAlias = other.Config\n",
        "func FSlice() { _ = MySlice{DotIdx: 1} }\n",
        "func FMap() { _ = MyMap{DotKey: 1} }\n",
        "func FArr() { _ = MyArr{DotIdx: 1} }\n",
        "func FAlias() { _ = MyAlias{DotIdx: 1} }\n",
        "func FGenMap() { _ = GenMap[int, int]{DotKey: 1} }\n",
        "func FNestedSlice() { _ = []MySlice{{DotIdx: 1}} }\n",
        "func FNestedMap() { _ = map[string]MyMap{\"a\": {DotKey: 1}} }\n",
        "func FNestedArrKey() { _ = map[MyArr]int{{DotIdx: 1}: 1} }\n",
        "func FNestedMapSlice() { _ = map[string]MySlice{\"a\": {DotIdx: 1}} }\n",
        "func FQualified() { _ = other.Headers{DotKey: 1} }\n",
        "func FExternalAlias() { _ = UnresolvedExternalAlias{DotKey: 1} }\n",
        "func FLocalShadowNonStruct() { type Config []int; _ = Config{DotIdx: 1} }\n",
        "func FStruct() { _ = Config{Timeout: 5} }\n",
        "func FStructAlias() { _ = ConfigAlias{Timeout: 5} }\n",
        "func FStructSlice() { _ = []Config{{Timeout: 5}} }\n",
        "func FStructPtrSlice() { _ = []*Config{{Timeout: 5}} }\n",
        "func FGenStruct() { _ = GenStruct[int]{Timeout: 5} }\n",
        "func FStructValRef() { _ = Config{Timeout: DotVal} }\n",
    );

    // Act & Assert: non-struct and unresolved/external types retain dot-import
    for sel in [
        "FSlice",
        "FMap",
        "FArr",
        "FAlias",
        "FGenMap",
        "FNestedSlice",
        "FNestedMap",
        "FNestedArrKey",
        "FNestedMapSlice",
        "FQualified",
        "FExternalAlias",
        "FLocalShadowNonStruct",
        "FStructValRef",
    ] {
        let deps = go_deps(src, Some(sel));
        assert!(
            deps.contains("import:example.com/dot"),
            "{sel} dropped dot-import: {deps:?}"
        );
    }

    // Act & Assert: provably-struct same-file types exclude field keys
    for sel in [
        "FStruct",
        "FStructAlias",
        "FStructSlice",
        "FStructPtrSlice",
        "FGenStruct",
    ] {
        let deps = go_deps(src, Some(sel));
        assert!(
            !deps.contains("import:example.com/dot"),
            "{sel} falsely retained dot-import: {deps:?}"
        );
    }
}

#[test]
fn test_go_pass44_iota_in_named_array_literal_key_still_drifts() {
    // Arrange (Pass 44 #7): `type A [4]int; const ( a = iota; b = unsafe.Sizeof(A{iota: 1}); c )`
    let src = concat!(
        "package p\n",
        "import \"unsafe\"\n",
        "type A [4]int\n",
        "const (\n",
        "    a = iota\n",
        "    b = unsafe.Sizeof(A{iota: 1})\n",
        "    c\n",
        ")\n",
    );
    let parsed = ParsedSource::new(
        LanguageId::Go,
        src.to_owned(),
        parse_source(LanguageId::Go, src).unwrap(),
    );

    // Act
    let vb = extract_from_tree_cached(&parsed, Some("b"), SliceKind::Value, "b").unwrap();
    let vc = extract_from_tree_cached(&parsed, Some("c"), SliceKind::Value, "c").unwrap();

    // Assert: `b` (iota=1) and `c` (iota=2) must differ because `A` is an array, not a struct
    assert_ne!(vb.sig, vc.sig);
}

fn collect_literal_keys(
    root: tree_sitter::Node<'_>,
) -> Vec<(tree_sitter::Node<'_>, tree_sitter::Node<'_>)> {
    let mut keys = Vec::new();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node.kind() == "keyed_element"
            && let Some(le) = node.child_by_field_name("key")
            && let Some(key_node) = le.named_child(0)
        {
            keys.push((key_node, le));
        }
        let mut cur = node.walk();
        for child in node.named_children(&mut cur) {
            stack.push(child);
        }
    }
    keys
}

#[test]
fn test_go_pass45_h1_perf_alias_chain_2k_decls() {
    use std::fmt::Write as _;
    use std::time::{Duration, Instant};

    // Arrange (#1): 200-step type alias chain + 2,000 struct declarations + 2,000 literal keys
    let mut chain_src =
        String::from("package p\nimport . \"example.com/dot\"\ntype T0 struct{ Dot int }\n");
    for i in 1..=200usize {
        writeln!(chain_src, "type T{i} T{}", i - 1).unwrap();
    }
    for i in 0..2_000usize {
        writeln!(chain_src, "type Extra{i} struct{{ X{i} int }}").unwrap();
    }
    chain_src.push_str("func F() {\n");
    for i in 0..2_000usize {
        writeln!(chain_src, "    _ = T200{{Dot: {i}}};").unwrap();
    }
    chain_src.push_str("}\n");

    // Act
    let bench_tree = parse_source(LanguageId::Go, &chain_src).unwrap();
    let keys = collect_literal_keys(bench_tree.root_node());
    assert_eq!(keys.len(), 2_000);
    let t_idx = Instant::now();
    let type_index = crate::extractors::languages::GoFileTypeIndex::build(
        bench_tree.root_node(),
        chain_src.as_bytes(),
    );
    for &(key_node, parent_node) in &keys {
        assert!(
            crate::extractors::languages::is_go_struct_composite_literal_field_key(
                key_node,
                parent_node,
                chain_src.as_bytes(),
                || Some(&type_index),
            )
        );
    }
    let idx_elapsed = t_idx.elapsed();

    let parsed_chain = ParsedSource::new(
        LanguageId::Go,
        chain_src.clone(),
        parse_source(LanguageId::Go, &chain_src).unwrap(),
    );
    let start = Instant::now();
    let chain_deps = extract_from_tree_cached(&parsed_chain, Some("F"), SliceKind::Deps, "F")
        .unwrap()
        .canonical;
    let elapsed = start.elapsed();

    // Assert
    let idx_cap = if cfg!(debug_assertions) {
        Duration::from_millis(200)
    } else {
        Duration::from_millis(20)
    };
    let time_cap = if cfg!(debug_assertions) {
        Duration::from_millis(500)
    } else {
        Duration::from_millis(100)
    };
    assert!(
        idx_elapsed < idx_cap,
        "GoFileTypeIndex::build + 2k literal checks took {idx_elapsed:?} (cap {idx_cap:?})"
    );
    assert!(
        elapsed < time_cap,
        "full extract 200-step Go chain + 2k decls + 2k keys took {elapsed:?} (cap {time_cap:?})"
    );
    assert!(
        !chain_deps.contains("import:example.com/dot"),
        "{chain_deps:?}"
    );
}

#[test]
fn test_go_pass45_h1_non_struct_200_chain_and_cycles() {
    use std::fmt::Write as _;

    let non_struct_chain = {
        let mut s = String::from("package p\nimport . \"example.com/dot\"\ntype B0 []int\n");
        for i in 1..=200usize {
            writeln!(s, "type B{i} B{}", i - 1).unwrap();
        }
        s.push_str("func F() { _ = B200{DotIdx: 1} }\n");
        s
    };
    let cycle_src = concat!(
        "package p\n",
        "import . \"example.com/dot\"\n",
        "type A B\n",
        "type B A\n",
        "type C *C\n",
        "func F() {\n",
        "    type L1 L2\n",
        "    type L2 L1\n",
        "    _ = A{DotA: 1}\n",
        "    _ = C{DotC: 1}\n",
        "    _ = L1{DotL: 1}\n",
        "}\n",
    );

    let non_struct_deps = go_deps(&non_struct_chain, Some("F"));
    let cycle_deps = go_deps(cycle_src, Some("F"));
    assert!(
        non_struct_deps.contains("import:example.com/dot"),
        "{non_struct_deps:?}"
    );
    assert!(
        cycle_deps.contains("import:example.com/dot"),
        "cyclic type chain should retain dot-import conservatively: {cycle_deps:?}"
    );
}

#[test]
fn test_go_pass45_m17_grouped_block_types_shadow_pkg_types() {
    // Arrange (#17): grouped block-local `type (...)` shadows package-level struct and vice versa
    let grouped_block_src = concat!(
        "package p\n",
        "import . \"example.com/dot\"\n",
        "type T1 struct{ DotIdx int }\n",
        "type PNon []int\n",
        "func FShadowStructWithSlice() {\n",
        "    type (\n",
        "        T1 []int\n",
        "        T2 T1\n",
        "    )\n",
        "    _ = T2{DotIdx: 1}\n",
        "}\n",
        "func FShadowSliceWithStruct() {\n",
        "    type (\n",
        "        PNon struct{ Exported int }\n",
        "        P2 PNon\n",
        "    )\n",
        "    _ = P2{Exported: 1}\n",
        "}\n",
    );

    // Act & Assert (#17)
    assert!(
        go_deps(grouped_block_src, Some("FShadowStructWithSlice"))
            .contains("import:example.com/dot"),
        "#17 block-local grouped `type (T1 []int; T2 T1)` fell through to pkg struct"
    );
    assert!(
        !go_deps(grouped_block_src, Some("FShadowSliceWithStruct"))
            .contains("import:example.com/dot"),
        "#17 block-local grouped `type (PNon struct; P2 PNon)` missed struct shadow"
    );
}

#[test]
fn test_go_pass45_m36_named_containers_and_ptr_aliases() {
    // Arrange (#36): named same-file container types + 1-level pointer aliases on elements
    let named_container_src = concat!(
        "package p\n",
        "import . \"example.com/dot\"\n",
        "type Item struct{ Exported int }\n",
        "type Items []Item\n",
        "type ItemMap map[string]Item\n",
        "type ItemPtr *Item\n",
        "type ItemPtr2 **Item\n",
        "type IntGrid [][]int\n",
        "func FItems() { _ = Items{{Exported: 1}} }\n",
        "func FItemMap() { _ = ItemMap{\"a\": {Exported: 1}} }\n",
        "func FSlicePtr() { _ = []ItemPtr{{Exported: 1}} }\n",
        "func FNegDoublePtr() { _ = []ItemPtr2{{Dot: 1}} }\n",
        "func FNegOuterPtr() { _ = ItemPtr{Dot: 1} }\n",
        "func FNegIntGrid() { _ = IntGrid{{Dot: 1}} }\n",
    );

    // Act & Assert (#36): positive container/pointer cases suppress dot-import
    for sel in ["FItems", "FItemMap", "FSlicePtr"] {
        let deps = go_deps(named_container_src, Some(sel));
        assert!(
            !deps.contains("import:example.com/dot"),
            "#36 {sel} falsely retained dot-import: {deps:?}"
        );
    }
    // Negative controls must preserve dot-import
    for sel in ["FNegDoublePtr", "FNegOuterPtr", "FNegIntGrid"] {
        let deps = go_deps(named_container_src, Some(sel));
        assert!(
            deps.contains("import:example.com/dot"),
            "#36 {sel} falsely dropped dot-import: {deps:?}"
        );
    }

    // Arrange & Act & Assert (#36 `iota` const normalization)
    let iota_src = concat!(
        "package p\n",
        "import \"unsafe\"\n",
        "type Item struct{ iota int }\n",
        "type Items []Item\n",
        "type NonStructItems [][]int\n",
        "const (\n",
        "    A = iota\n",
        "    B = unsafe.Sizeof(Items{{iota: 1}})\n",
        "    C\n",
        ")\n",
        "const (\n",
        "    D = iota\n",
        "    E = unsafe.Sizeof(NonStructItems{{iota: 1}})\n",
        "    F\n",
        ")\n",
    );
    let parsed_iota = ParsedSource::new(
        LanguageId::Go,
        iota_src.to_owned(),
        parse_source(LanguageId::Go, iota_src).unwrap(),
    );
    let vb = extract_from_tree_cached(&parsed_iota, Some("B"), SliceKind::Value, "B").unwrap();
    let vc = extract_from_tree_cached(&parsed_iota, Some("C"), SliceKind::Value, "C").unwrap();
    let ve = extract_from_tree_cached(&parsed_iota, Some("E"), SliceKind::Value, "E").unwrap();
    let vf = extract_from_tree_cached(&parsed_iota, Some("F"), SliceKind::Value, "F").unwrap();
    assert_eq!(vb.sig, vc.sig, "#36 Items{{iota: 1}} key is struct field");
    assert_ne!(
        ve.sig, vf.sig,
        "#36 NonStructItems{{iota: 1}} key IS iota ref"
    );
}

#[test]
fn test_go_pass46_generic_containers_and_ptr_aliases_resolve_struct_keys() {
    // Arrange (Pass 46 #6): bounded generic container instantiation (`Box[S]`, `GenMap[K, V]`,
    // `Ptr[S]`, nested `Box[Box[S]]`, aliases, self-named params) with double-ptr, outer-ptr,
    // scope-shadowing, and recursive-generic negative controls.
    let src = concat!(
        "package p\n",
        "import . \"example.com/dot\"\n",
        "type S struct{ iota, Field int }\n",
        "type T struct{ Field int }\n",
        "type Box[T any] []T\n",
        "type GenMap[K comparable, V any] map[K]V\n",
        "type Ptr[T any] = *T\n",
        "type SBox = Box[S]\n",
        "type AliasSlice = []S\n",
        "type Wrap[S any] AliasSlice\n",
        "type AliasPtr = *Ptr[S]\n",
        "type Rec[T any] []Rec[T]\n",
        "type Bad[T any] Bad[Bad[T]]\n",
        "type SelfPtr[T any] = *SelfPtr[T]\n",
        "func FBox() { _ = Box[S]{{Field: 1}} }\n",
        "func FGenMapVal() { _ = GenMap[string, S]{\"k\": {Field: 1}} }\n",
        "func FGenMapKey() { _ = GenMap[S, int]{{Field: 1}: 1} }\n",
        "func FSlicePtr() { _ = []Ptr[S]{{Field: 1}} }\n",
        "func FBoxPtr() { _ = Box[Ptr[S]]{{Field: 1}} }\n",
        "func FBoxBox() { _ = Box[Box[S]]{{{Field: 1}}} }\n",
        "func FSBox() { _ = SBox{{Field: 1}} }\n",
        "func FSelfNamedParam() { _ = Box[T]{{Field: 1}} }\n",
        "func FWrapFileScope() { _ = Wrap[int]{{Field: 1}} }\n",
        "func FAliasLexical() { type S []int; _ = SBox{{Field: 1}} }\n",
        "func FNegGenMapStringKey() { _ = GenMap[string, S]{{Dot: 1}: 1} }\n",
        "func FNegDoublePtr() { _ = []Ptr[Ptr[S]]{{Dot: 1}} }\n",
        "func FNegOuterPtr() { _ = Ptr[S]{Dot: 1} }\n",
        "func FNegAliasDoublePtr() { _ = []AliasPtr{{Dot: 1}} }\n",
        "func FNegWrongArity() { _ = Box[S, int]{{Dot: 1}} }\n",
        "func FNegMissingArgs() { _ = Box{{Dot: 1}} }\n",
        "func FNegShadowedByFnTp[S any]() { _ = Box[S]{{Dot: 1}} }\n",
        "func FNegRec() { _ = Rec[S]{{Dot: 1}} }\n",
        "func FNegBad() { _ = Bad[S]{{Dot: 1}} }\n",
        "func FNegSelfPtr() { _ = []SelfPtr[S]{{Dot: 1}} }\n",
    );

    // Act & Assert: positive generic instantiations exclude field keys (no dot-import)
    for sel in [
        "FBox",
        "FGenMapVal",
        "FGenMapKey",
        "FSlicePtr",
        "FBoxPtr",
        "FBoxBox",
        "FSBox",
        "FSelfNamedParam",
        "FWrapFileScope",
        "FAliasLexical",
    ] {
        let deps = go_deps(src, Some(sel));
        assert!(
            !deps.contains("import:example.com/dot"),
            "#6 {sel} falsely retained dot-import: {deps:?}"
        );
    }

    // Negative controls must terminate fast and retain dot-import
    for sel in [
        "FNegGenMapStringKey",
        "FNegDoublePtr",
        "FNegOuterPtr",
        "FNegAliasDoublePtr",
        "FNegWrongArity",
        "FNegMissingArgs",
        "FNegShadowedByFnTp",
        "FNegRec",
        "FNegBad",
        "FNegSelfPtr",
    ] {
        let deps = go_deps(src, Some(sel));
        assert!(
            deps.contains("import:example.com/dot"),
            "#6 {sel} falsely dropped dot-import: {deps:?}"
        );
    }
}

#[test]
fn test_go_pass46_generic_containers_iota_const_stability() {
    // Arrange (Pass 46 #6): `iota` const stability across generic containers
    let iota_src = concat!(
        "package p\n",
        "import \"unsafe\"\n",
        "type S struct{ iota, Field int }\n",
        "type Box[T any] []T\n",
        "type GenMap[K comparable, V any] map[K]V\n",
        "const (\n",
        "    A = iota\n",
        "    B = unsafe.Sizeof(Box[S]{{iota: 1}})\n",
        "    C\n",
        ")\n",
        "const (\n",
        "    D = iota\n",
        "    E = unsafe.Sizeof(GenMap[string, S]{\"k\": {iota: 1}})\n",
        "    F\n",
        ")\n",
        "const (\n",
        "    G = iota\n",
        "    H = unsafe.Sizeof(GenMap[string, []int]{\"k\": {iota: 1}})\n",
        "    I\n",
        ")\n",
    );
    let parsed_iota = ParsedSource::new(
        LanguageId::Go,
        iota_src.to_owned(),
        parse_source(LanguageId::Go, iota_src).unwrap(),
    );
    let val = |sel: &str| {
        extract_from_tree_cached(&parsed_iota, Some(sel), SliceKind::Value, sel)
            .unwrap()
            .sig
    };

    // Act & Assert
    assert_eq!(
        val("B"),
        val("C"),
        "#6 Box[S]{{iota: 1}} key is struct field"
    );
    assert_eq!(
        val("E"),
        val("F"),
        "#6 GenMap[string, S]{{\"k\": {{iota: 1}}}} key is struct field"
    );
    assert_ne!(
        val("H"),
        val("I"),
        "#6 GenMap[string, []int]{{\"k\": {{iota: 1}}}} key IS iota ref"
    );
}

#[test]
fn test_go_pass47_method_receiver_type_param_shadows_struct_literal_keys() {
    // Arrange (#24): `func (b Box[S]) m_slice()` must shadow top-level `type S struct{ Foo int }`
    // identically to `func f_slice[S any]()`, while unshadowed `T` still resolves `S`.
    let src = concat!(
        "package p\n",
        "import . \"example.com/pkg\"\n",
        "type S struct{ Foo int }\n",
        "type Box[T any] struct{}\n",
        "type BoxSlice[T any] []T\n",
        "func f_slice[S any]() any { return []S{{Foo: 1}} }\n",
        "func (b Box[S]) m_slice() any { return []S{{Foo: 1}} }\n",
        "func (b *Box[S]) m_ptr_slice() any { return []S{{Foo: 1}} }\n",
        "func (b Box[S]) m_box() any { return BoxSlice[S]{{Foo: 1}} }\n",
        "func (b Box[T]) m_unshadowed() any { return []S{{Foo: 1}} }\n",
    );

    // Act & Assert
    for sel in ["f_slice", "Box.m_slice", "Box.m_ptr_slice", "Box.m_box"] {
        let deps = go_deps(src, Some(sel));
        assert!(
            deps.contains("import:example.com/pkg"),
            "#24 {sel} dropped dot-import: {deps:?}"
        );
    }
    let unshadowed = go_deps(src, Some("Box.m_unshadowed"));
    assert!(
        !unshadowed.contains("import:example.com/pkg"),
        "#24 Box.m_unshadowed falsely retained dot-import: {unshadowed:?}"
    );
}

#[test]
fn test_go_pass47_generic_type_resolver_bounds_single_literal() {
    use std::time::{Duration, Instant};

    // Arrange (#2 Repro A): P=500, D=100, K=300 single nested generic literal with `iota: nil`
    const P: usize = 500;
    const D: usize = 100;
    const K: usize = 300;
    let tparams = (0..P)
        .map(|i| format!("T{i}"))
        .collect::<Vec<_>>()
        .join(", ");
    let targs = vec!["int"; P].join(", ");
    let mut single_src = format!(
        "package p\nimport \"unsafe\"\nimport . \"example.com/dot\"\ntype Wrap[{tparams} any] []Wrap[{tparams}]\nconst (\n    C0 = iota\n    L = unsafe.Sizeof(Wrap[{targs}]{{ "
    );
    for _ in 1..D {
        single_src.push('{');
    }
    for i in 0..K {
        if i > 0 {
            single_src.push_str(", ");
        }
        single_src.push_str("iota: nil");
    }
    for _ in 1..D {
        single_src.push('}');
    }
    single_src.push_str(" })\n    C2\n)\n");

    let parsed_single = ParsedSource::new(
        LanguageId::Go,
        single_src.clone(),
        parse_source(LanguageId::Go, &single_src).unwrap(),
    );

    // Act (Repro A): measure (exists), (value), and (deps)
    let t_single = Instant::now();
    let ex_l = extract_from_tree_cached(&parsed_single, Some("L"), SliceKind::Exists, "L").unwrap();
    let val_l = extract_from_tree_cached(&parsed_single, Some("L"), SliceKind::Value, "L").unwrap();
    let val_c2 =
        extract_from_tree_cached(&parsed_single, Some("C2"), SliceKind::Value, "C2").unwrap();
    let deps_l = extract_from_tree_cached(&parsed_single, Some("L"), SliceKind::Deps, "L").unwrap();
    let single_elapsed = t_single.elapsed();

    // Assert (Repro A)
    assert_eq!(ex_l.canonical, "exists");
    assert_ne!(val_l.sig, val_c2.sig);
    assert_ne!(deps_l.canonical, "");
    let single_cap = if cfg!(debug_assertions) {
        Duration::from_millis(100)
    } else {
        Duration::from_millis(20)
    };
    assert!(
        single_elapsed < single_cap,
        "P={P}, D={D}, K={K} single generic literal took {single_elapsed:?} (cap {single_cap:?})"
    );
}

#[test]
fn test_go_pass47_generic_type_resolver_bounds_distinct_literals() {
    use std::fmt::Write as _;
    use std::time::{Duration, Instant};

    // Arrange (#2 Repro B): K=100 distinct W0..W99 literals in `const` (both P=500 and P=64)
    const D: usize = 100;
    for distinct_p in [500usize, 64usize] {
        let dparams = (0..distinct_p)
            .map(|i| format!("T{i}"))
            .collect::<Vec<_>>()
            .join(", ");
        let dargs = vec!["int"; distinct_p].join(", ");
        let mut distinct_src = String::from("package p\nimport \"unsafe\"\n");
        for w in 0..100usize {
            writeln!(distinct_src, "type W{w}[{dparams} any] []W{w}[{dparams}]").unwrap();
        }
        distinct_src.push_str("const (\n    K0 = iota\n");
        for w in 0..100usize {
            write!(distinct_src, "    L{w} = unsafe.Sizeof(W{w}[{dargs}]{{ ").unwrap();
            for _ in 1..D {
                distinct_src.push('{');
            }
            distinct_src.push_str("iota: nil");
            for _ in 1..D {
                distinct_src.push('}');
            }
            distinct_src.push_str(" })\n");
        }
        distinct_src.push_str(")\n");

        let parsed_distinct = ParsedSource::new(
            LanguageId::Go,
            distinct_src.clone(),
            parse_source(LanguageId::Go, &distinct_src).unwrap(),
        );
        let t_dist = Instant::now();
        let ex_d =
            extract_from_tree_cached(&parsed_distinct, Some("L99"), SliceKind::Exists, "L99")
                .unwrap();
        let val_d =
            extract_from_tree_cached(&parsed_distinct, Some("L99"), SliceKind::Value, "L99")
                .unwrap();
        let deps_d =
            extract_from_tree_cached(&parsed_distinct, Some("L99"), SliceKind::Deps, "L99")
                .unwrap();
        let dist_elapsed = t_dist.elapsed();
        assert_eq!(ex_d.canonical, "exists");
        assert_ne!(val_d.canonical, "");
        assert_ne!(deps_d.canonical, "");
        let dist_cap = if cfg!(debug_assertions) {
            Duration::from_millis(1_500)
        } else {
            Duration::from_millis(250)
        };
        assert!(
            dist_elapsed < dist_cap,
            "K=100 distinct W0..W99 (P={distinct_p}, D={D}) took {dist_elapsed:?} (cap {dist_cap:?})"
        );
    }
}

#[test]
fn test_go_pass47_generic_type_resolver_param_count_cap_64() {
    // Arrange & Assert: 64-param generic struct still resolves, 65-param fails closed safely
    let p64 = (0..64)
        .map(|i| format!("T{i}"))
        .collect::<Vec<_>>()
        .join(", ");
    let a64 = vec!["int"; 64].join(", ");
    let p65 = (0..65)
        .map(|i| format!("T{i}"))
        .collect::<Vec<_>>()
        .join(", ");
    let a65 = vec!["int"; 65].join(", ");
    let cap_src = format!(
        "package p\nimport . \"example.com/dot\"\ntype G64[{p64} any] struct{{ Field int }}\ntype G65[{p65} any] struct{{ Field int }}\nfunc F64() {{ _ = G64[{a64}]{{Field: 1}} }}\nfunc F65() {{ _ = G65[{a65}]{{Field: 1}} }}\n"
    );
    assert!(!go_deps(&cap_src, Some("F64")).contains("import:example.com/dot"));
    assert!(go_deps(&cap_src, Some("F65")).contains("import:example.com/dot"));
}

#[test]
fn test_go_pass48_h2_type_param_cache_scales_and_generic_receiver_shadows() {
    use std::fmt::Write as _;
    use std::time::{Duration, Instant};

    // Arrange (#2): K=4,000 type params + M=4,000 struct literals in a single function AND a
    // generic receiver method, plus K>64 shadowing and bounded multi-function file work.
    const K: usize = 4_000;
    const M: usize = 4_000;
    let decl_params = (0..K)
        .map(|i| format!("T{i} any"))
        .collect::<Vec<_>>()
        .join(", ");
    let recv_args = (0..K)
        .map(|i| format!("T{i}"))
        .collect::<Vec<_>>()
        .join(", ");
    let mut big_src = format!(
        "package p\nimport . \"example.com/other\"\ntype S struct{{ Exported int }}\ntype Box[{decl_params}] struct{{}}\nfunc Big[{decl_params}]() {{\n"
    );
    for _ in 0..M {
        big_src.push_str("    _ = S{Exported: 1}\n");
    }
    writeln!(big_src, "}}\nfunc (b Box[{recv_args}]) BigMethod() {{").unwrap();
    for _ in 0..M {
        big_src.push_str("    _ = S{Exported: 1}\n");
    }
    big_src.push_str("}\n");

    let parsed = ParsedSource::new(
        LanguageId::Go,
        big_src.clone(),
        parse_source(LanguageId::Go, &big_src).unwrap(),
    );

    // Act & Assert: GoFileTypeIndex checks and full extract scale cleanly in O(K + M)
    let bench_tree = parse_source(LanguageId::Go, &big_src).unwrap();
    let keys = collect_literal_keys(bench_tree.root_node());
    let t_type = Instant::now();
    let type_index = crate::extractors::languages::GoFileTypeIndex::build(
        bench_tree.root_node(),
        big_src.as_bytes(),
    );
    for &(key_node, parent_node) in &keys {
        assert!(
            crate::extractors::languages::is_go_struct_composite_literal_field_key(
                key_node,
                parent_node,
                big_src.as_bytes(),
                || Some(&type_index),
            )
        );
    }
    let idx_elapsed = t_type.elapsed();
    let idx_cap = if cfg!(debug_assertions) {
        Duration::from_millis(500)
    } else {
        Duration::from_millis(50)
    };
    assert!(idx_elapsed < idx_cap, "type_index {idx_elapsed:?}");

    let _ = extract_from_tree_cached(&parsed, Some("Big"), SliceKind::Exists, "Big").unwrap();
    let cap = if cfg!(debug_assertions) {
        Duration::from_millis(1_000)
    } else {
        Duration::from_millis(150)
    };
    for sel in ["Big", "Box.BigMethod"] {
        let t = Instant::now();
        let deps = extract_from_tree_cached(&parsed, Some(sel), SliceKind::Deps, sel)
            .unwrap()
            .canonical;
        let elapsed = t.elapsed();
        assert!(elapsed < cap, "K={K}, M={M} {sel} took {elapsed:?}");
        assert!(
            !deps.contains("import:example.com/other"),
            "{sel}: {deps:?}"
        );
    }
}

#[test]
fn test_go_pass48_h2_type_param_over_64_shadows_and_multi_fn_work_bounds() {
    use std::fmt::Write as _;
    use std::time::{Duration, Instant};

    // Type param > MAX_GO_TYPE_PARAMS (64) named `S` still shadows top-level `type S struct`
    let p99 = (0..99)
        .map(|i| format!("T{i}"))
        .collect::<Vec<_>>()
        .join(", ");
    let shadow_src = format!(
        "package p\nimport . \"example.com/other\"\ntype S struct{{ Exported int }}\ntype Box[{p99}, S any] struct{{}}\nfunc BigS[{p99}, S any]() {{ _ = S{{Exported: 1}} }}\nfunc (b Box[{p99}, S]) MethodS() {{ _ = S{{Exported: 1}} }}\n"
    );
    assert!(go_deps(&shadow_src, Some("BigS")).contains("import:example.com/other"));
    assert!(go_deps(&shadow_src, Some("Box.MethodS")).contains("import:example.com/other"));

    // Many functions with >MAX_GO_TYPE_PARAMS stay bounded and resolve accurately without shared work corruption
    let p200 = (0..200)
        .map(|i| format!("T{i}"))
        .collect::<Vec<_>>()
        .join(", ");
    let mut many_src =
        String::from("package p\nimport . \"example.com/other\"\ntype S struct{ Exported int }\n");
    for i in 0..1_000usize {
        writeln!(
            many_src,
            "func F{i}[{p200} any]() {{ _ = S{{Exported: 1}} }}"
        )
        .unwrap();
    }
    let parsed_many = ParsedSource::new(
        LanguageId::Go,
        many_src.clone(),
        parse_source(LanguageId::Go, &many_src).unwrap(),
    );
    let t_many = Instant::now();
    let f0_deps = extract_from_tree_cached(&parsed_many, Some("F0"), SliceKind::Deps, "F0")
        .unwrap()
        .canonical;
    let f999_deps = extract_from_tree_cached(&parsed_many, Some("F999"), SliceKind::Deps, "F999")
        .unwrap()
        .canonical;
    let many_elapsed = t_many.elapsed();
    let many_cap = if cfg!(debug_assertions) {
        Duration::from_secs(2)
    } else {
        Duration::from_millis(250)
    };
    assert!(
        many_elapsed < many_cap,
        "1000 funcs x 200 type params took {many_elapsed:?} (cap {many_cap:?})"
    );
    assert_eq!(f0_deps, "");
    assert_eq!(f999_deps, "");
}

#[test]
fn test_go_pass48_m19_m20_labeled_and_self_ref_local_types_deps() {
    // Arrange (#19 & #20): labeled local `type` declarations (including nested labels and switch
    // case bodies) and self-referential local `type_spec`/`type_alias` scopes.
    let src = concat!(
        "package p\n",
        "import ( . \"example.com/testmod/other\"; \"unsafe\" )\n",
        "type S struct{ Exported int }\n",
        "type NonStruct []int\n",
        "type T2 struct{ Exported int }\n",
        "func LabeledLocalShadow() { L: type S map[int]int; _ = S{Exported: 1}; if false { goto L } }\n",
        "func NestedLabeledLocalShadow() { L1: L2: type S map[int]int; _ = S{Exported: 1}; if false { goto L1; goto L2 } }\n",
        "func LabeledSwitchCaseShadow(k int) { switch k { case 1: L: type S []int; _ = S{Exported: 1}; if false { goto L } } }\n",
        "func LabeledLocalStructShadow() { L: type NonStruct struct{ Exported int }; _ = NonStruct{Exported: 1}; if false { goto L } }\n",
        "func SelfRefType() { type S [unsafe.Sizeof(func() { var _ = S{Exported: 1} })]int; var _ S }\n",
        "func SelfRefAlias() { type S = [unsafe.Sizeof(func() { var _ = S{Exported: 1} })]int; var _ S }\n",
        "func LabeledSelfRefType() { L: type S [unsafe.Sizeof(func() { var _ = S{Exported: 1} })]int; var _ S; if false { goto L } }\n",
        "func SelfRefLocalStruct() {\n",
        "    type NonStruct struct { Exported int; f [unsafe.Sizeof(func() { var _ = NonStruct{Exported: 1} })]int }\n",
        "    var _ NonStruct\n",
        "}\n",
        "func SelfRefCycle() { type S *S; _ = S{Exported: 1} }\n",
        "func GroupedForwardRef() { type ( T1 T2; T2 []int ); _ = T1{Exported: 1} }\n",
        "func GroupedAfterDecl() { type ( T1 T2; T2 []int ); _ = T2{Exported: 1} }\n",
    );

    // Act & Assert: non-struct shadows & self-refs retain dot-import
    for sel in [
        "LabeledLocalShadow",
        "NestedLabeledLocalShadow",
        "LabeledSwitchCaseShadow",
        "SelfRefType",
        "SelfRefAlias",
        "LabeledSelfRefType",
        "SelfRefCycle",
        "GroupedAfterDecl",
    ] {
        let deps = go_deps(src, Some(sel));
        assert!(
            deps.contains("import:example.com/testmod/other"),
            "{sel} dropped dot-import: {deps:?}"
        );
    }

    // Local struct shadows & forward-to-outer `T1 T2` resolve to struct (suppress dot-import)
    for sel in [
        "LabeledLocalStructShadow",
        "SelfRefLocalStruct",
        "GroupedForwardRef",
    ] {
        let deps = go_deps(src, Some(sel));
        assert!(
            !deps.contains("import:example.com/testmod/other"),
            "{sel} falsely retained dot-import: {deps:?}"
        );
    }
}

#[test]
fn test_go_pass48_m19_m20_labeled_and_self_ref_local_types_iota() {
    // Arrange (#19 & #20): `iota` tracking under labeled and self-referential local types.
    let iota_src = concat!(
        "package p\n",
        "import \"unsafe\"\n",
        "type S struct{ iota int }\n",
        "const (\n",
        "    A1 = iota\n",
        "    B1 = unsafe.Sizeof(func() {\n",
        "    L:\n",
        "        type S map[int]int\n",
        "        _ = S{iota: 1}\n",
        "        if false { goto L }\n",
        "    })\n",
        "    C1\n",
        ")\n",
        "const (\n",
        "    A2 = iota\n",
        "    B2 = unsafe.Sizeof(func() {\n",
        "        type S [unsafe.Sizeof(func() { var _ = S{iota: 1} })]int\n",
        "        var _ S\n",
        "    })\n",
        "    C2\n",
        ")\n",
    );
    let parsed_iota = ParsedSource::new(
        LanguageId::Go,
        iota_src.to_owned(),
        parse_source(LanguageId::Go, iota_src).unwrap(),
    );
    let val = |sel: &str| {
        extract_from_tree_cached(&parsed_iota, Some(sel), SliceKind::Value, sel)
            .unwrap()
            .sig
    };
    assert_ne!(val("B1"), val("C1"), "#19 labeled local type keeps iota");
    assert_ne!(val("B2"), val("C2"), "#20 self-ref local type keeps iota");
}

#[test]
fn test_go_pass49_h1_dos_660_nested_blocks_plus_15k_local_types_fast() {
    use std::fmt::Write as _;
    use std::time::{Duration, Instant};

    // Arrange (Pass 49 #1): 660 funcs x 50 nested blocks + z_big (15k local types + 3k struct literals)
    let mut src = String::from("package p\nimport . \"example.com/dot\"\ntype S struct{ F int }\n");
    for i in 0..660usize {
        writeln!(src, "func f_{i}() {{").unwrap();
        for _ in 0..50usize {
            src.push_str("{ _ = S{F: 1}; ");
        }
        for _ in 0..50usize {
            src.push('}');
        }
        src.push_str("\n}\n");
    }
    src.push_str("func z_big() {\n");
    for i in 0..15_000usize {
        writeln!(src, "    type T{i} int").unwrap();
    }
    for _ in 0..3_000usize {
        src.push_str("    _ = S{F: 1}\n");
    }
    src.push_str("}\n");

    let parsed = ParsedSource::new(
        LanguageId::Go,
        src.clone(),
        parse_source(LanguageId::Go, &src).unwrap(),
    );

    // Act
    let t0 = Instant::now();
    let f_deps = extract_from_tree_cached(&parsed, Some("f_659"), SliceKind::Deps, "f_659")
        .unwrap()
        .canonical;
    let z_deps = extract_from_tree_cached(&parsed, Some("z_big"), SliceKind::Deps, "z_big")
        .unwrap()
        .canonical;
    let elapsed = t0.elapsed();

    // Assert
    let cap = if cfg!(debug_assertions) {
        Duration::from_secs(3)
    } else {
        Duration::from_millis(300)
    };
    assert!(
        elapsed < cap,
        "Pass 49 #1 dos.go took {elapsed:?} (cap {cap:?})"
    );
    assert_eq!(f_deps, "");
    assert_eq!(z_deps, "");
}

#[test]
fn test_go_pass49_h2_claim_order_and_parallel_determinism() {
    use std::fmt::Write as _;

    // Arrange (Pass 49 #2): z_target extracted alone vs after 1,300 funcs x 105 blocks, and in parallel
    let mut src = String::from("package p\nimport . \"example.com/dot\"\ntype S struct{ F int }\n");
    for i in 0..1_300usize {
        writeln!(src, "func f_{i}() {{").unwrap();
        for _ in 0..105usize {
            src.push('{');
        }
        src.push_str("_ = S{F: 1}");
        for _ in 0..105usize {
            src.push('}');
        }
        src.push_str("\n}\n");
    }
    src.push_str("func z_target() { _ = S{F: 1} }\n");

    let tree = parse_source(LanguageId::Go, &src).unwrap();

    // Act 1: z_target alone
    let parsed_alone = ParsedSource::new(LanguageId::Go, src.clone(), tree.clone());
    let alone = extract_from_tree_cached(&parsed_alone, Some("z_target"), SliceKind::Deps, "z")
        .unwrap()
        .canonical;

    // Act 2: z_target after all 1,300 functions (exceeding 65_536 blocks and 128_000 work)
    let parsed_after = ParsedSource::new(LanguageId::Go, src.clone(), tree.clone());
    for i in 0..1_300usize {
        let sel = format!("f_{i}");
        let d = extract_from_tree_cached(&parsed_after, Some(&sel), SliceKind::Deps, &sel)
            .unwrap()
            .canonical;
        assert_eq!(d, "", "{sel}");
    }
    let after = extract_from_tree_cached(&parsed_after, Some("z_target"), SliceKind::Deps, "z")
        .unwrap()
        .canonical;

    // Act 3: concurrent extraction across threads on a fresh ParsedSource
    let parsed_par = ParsedSource::new(LanguageId::Go, src, tree);
    let par_results: Vec<String> = std::thread::scope(|s| {
        let mut handles = Vec::new();
        for t in 0..4usize {
            let p = &parsed_par;
            handles.push(s.spawn(move || {
                for i in (t..1_300).step_by(4) {
                    let sel = format!("f_{i}");
                    let d = extract_from_tree_cached(p, Some(&sel), SliceKind::Deps, &sel)
                        .unwrap()
                        .canonical;
                    assert_eq!(d, "");
                }
                extract_from_tree_cached(p, Some("z_target"), SliceKind::Deps, "z")
                    .unwrap()
                    .canonical
            }));
        }
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });

    // Assert
    assert_eq!(alone, "");
    assert_eq!(after, alone);
    for r in par_results {
        assert_eq!(r, alone);
    }
}

fn push_pass50_target_literal(
    src: &mut String,
    field_count: usize,
    slice_depth: usize,
    use_generic_chain: bool,
) {
    use std::fmt::Write as _;

    let elem_depth = if use_generic_chain {
        src.push_str("G100[S]");
        1usize
    } else {
        for _ in 0..slice_depth {
            src.push_str("[]");
        }
        src.push('S');
        slice_depth
    };
    for _ in 0..=elem_depth {
        src.push('{');
    }
    for i in 0..field_count {
        if i > 0 {
            src.push(',');
        }
        write!(src, "F{i}:{i}").unwrap();
    }
    for _ in 0..=elem_depth {
        src.push('}');
    }
}

fn push_pass50_interleaved_node(src: &mut String, depth: usize) {
    for d in 0..depth {
        if d + 1 == depth {
            src.push_str("[]Node{{A:1,B:2}}");
        } else {
            src.push_str("[]Node{{A:1,Child:");
        }
    }
    for d in (0..depth).rev() {
        if d + 1 != depth {
            src.push_str(",B:2}}");
        }
    }
}

fn build_pass50_saturated_go_src(
    field_count: usize,
    slice_depth: usize,
    use_generic_chain: bool,
    sharded_saturate: bool,
) -> String {
    use std::fmt::Write as _;

    let mut src = String::from(
        "package p\nimport . \"fmt\"\nimport \"unsafe\"\ntype S struct {\n    iota int\n",
    );
    for i in 0..field_count {
        writeln!(src, "    F{i} int").unwrap();
    }
    src.push_str("}\ntype Node struct { A, B int; Child []Node }\n");
    if use_generic_chain {
        src.push_str("type G0[T any] = []T\n");
        for i in 1..=100usize {
            writeln!(src, "type G{i}[T any] = G{}[T]", i - 1).unwrap();
        }
    }
    if !sharded_saturate {
        src.push_str("func Saturate() {\n");
    }
    for batch in 0..66usize {
        if sharded_saturate {
            writeln!(src, "func Saturate_{batch}() {{").unwrap();
        }
        src.push_str("    _ = []S{");
        for j in 0..1_000usize {
            if j > 0 {
                src.push(',');
            }
            src.push_str("{F0:0}");
        }
        src.push_str("}\n");
        if sharded_saturate {
            src.push_str("}\n");
        }
    }
    if !sharded_saturate {
        src.push_str("}\n");
    }
    src.push_str("func Target() {\n    _ = ");
    push_pass50_target_literal(&mut src, field_count, slice_depth, use_generic_chain);
    src.push_str("\n    _ = Sprintf\n}\nfunc TargetNoDot() {\n    _ = ");
    push_pass50_target_literal(&mut src, field_count, slice_depth, use_generic_chain);
    src.push_str("\n}\nfunc TargetInterleaved() {\n    _ = ");
    push_pass50_interleaved_node(&mut src, 40);
    src.push_str(
        "\n}\nconst (\n    C0 = iota\n    C1 = unsafe.Sizeof([]S{{iota: 1}})\n    C2\n)\nconst (\n    D0 = iota\n    D1 = unsafe.Sizeof([][]int{{iota: 1}})\n    D2\n)\n",
    );
    src
}

fn assert_pass50_dos_fast(label: &str, src: String) {
    use std::time::{Duration, Instant};

    let tree = parse_source(LanguageId::Go, &src).unwrap();
    let parsed_cold = ParsedSource::new(LanguageId::Go, src.clone(), tree.clone());
    let cold_target = extract_from_tree_cached(&parsed_cold, Some("Target"), SliceKind::Deps, "T")
        .unwrap()
        .canonical;

    // Saturate GoFileTypeIndex::literal_is_struct past MAX_GO_LITERAL_CACHE_ENTRIES (65,536).
    let parsed_sat = ParsedSource::new(LanguageId::Go, src, tree);
    let sat_deps = extract_from_tree_cached(&parsed_sat, Some("Saturate"), SliceKind::Deps, "S")
        .unwrap()
        .canonical;
    assert_eq!(sat_deps, "");

    let t0 = Instant::now();
    let target_deps = extract_from_tree_cached(&parsed_sat, Some("Target"), SliceKind::Deps, "T")
        .unwrap()
        .canonical;
    let target_elapsed = t0.elapsed();
    let no_dot_deps =
        extract_from_tree_cached(&parsed_sat, Some("TargetNoDot"), SliceKind::Deps, "TN")
            .unwrap()
            .canonical;
    let interleaved_deps = extract_from_tree_cached(
        &parsed_sat,
        Some("TargetInterleaved"),
        SliceKind::Deps,
        "TI",
    )
    .unwrap()
    .canonical;

    let cap = if cfg!(debug_assertions) {
        Duration::from_secs(2)
    } else {
        Duration::from_millis(150)
    };
    assert_eq!(cold_target, "import:fmt");
    assert_eq!(target_deps, cold_target, "{label}: Target deps changed");
    assert_eq!(no_dot_deps, "", "{label}: TargetNoDot retained dot-import");
    assert_eq!(
        interleaved_deps, "",
        "{label}: TargetInterleaved retained dot-import"
    );
    assert!(
        target_elapsed < cap,
        "{label} took {target_elapsed:?} (cap {cap:?}) after 66,000-literal cache saturation"
    );
}

#[test]
fn test_go_pass50_literal_cache_saturation_generic_chain_fast() {
    let src = build_pass50_saturated_go_src(4_000, 1, true, false);
    assert_pass50_dos_fast("generic-chain-k4000", src);
}

#[test]
fn test_go_pass50_literal_cache_saturation_depth80_slice_fast() {
    let src = build_pass50_saturated_go_src(4_000, 80, false, false);
    assert_pass50_dos_fast("depth80-slice-k4000", src);
}

#[test]
fn test_go_pass50_saturated_cache_parallel_determinism() {
    // Arrange: baseline from unsaturated ParsedSource vs concurrent saturated extraction.
    let src = build_pass50_saturated_go_src(500, 1, true, true);
    let tree = parse_source(LanguageId::Go, &src).unwrap();
    let parsed_alone = ParsedSource::new(LanguageId::Go, src.clone(), tree.clone());
    let alone_target =
        extract_from_tree_cached(&parsed_alone, Some("Target"), SliceKind::Deps, "T")
            .unwrap()
            .canonical;
    let alone_no_dot =
        extract_from_tree_cached(&parsed_alone, Some("TargetNoDot"), SliceKind::Deps, "TN")
            .unwrap()
            .canonical;
    let val = |p: &ParsedSource, sel: &str| {
        extract_from_tree_cached(p, Some(sel), SliceKind::Value, sel)
            .unwrap()
            .sig
    };
    let struct_iota_1 = val(&parsed_alone, "C1");
    let struct_iota_2 = val(&parsed_alone, "C2");
    let slice_iota_1 = val(&parsed_alone, "D1");
    let slice_iota_2 = val(&parsed_alone, "D2");
    assert_eq!(struct_iota_1, struct_iota_2);
    assert_ne!(slice_iota_1, slice_iota_2);

    // Act: 4 threads saturate 66,000 literals in parallel and extract Target/TargetNoDot/const.
    let parsed_par = ParsedSource::new(LanguageId::Go, src, tree);
    let results: Vec<(String, String, String, String)> = std::thread::scope(|s| {
        (0..4usize)
            .map(|t| {
                let p = &parsed_par;
                s.spawn(move || {
                    for b in (t..66usize).step_by(4) {
                        let sel = format!("Saturate_{b}");
                        let d = extract_from_tree_cached(p, Some(&sel), SliceKind::Deps, &sel)
                            .unwrap()
                            .canonical;
                        assert_eq!(d, "");
                    }
                    let tgt = extract_from_tree_cached(p, Some("Target"), SliceKind::Deps, "T")
                        .unwrap()
                        .canonical;
                    let nd =
                        extract_from_tree_cached(p, Some("TargetNoDot"), SliceKind::Deps, "TN")
                            .unwrap()
                            .canonical;
                    let s_iota = extract_from_tree_cached(p, Some("C1"), SliceKind::Value, "C1")
                        .unwrap()
                        .sig;
                    let arr_iota = extract_from_tree_cached(p, Some("D1"), SliceKind::Value, "D1")
                        .unwrap()
                        .sig;
                    (tgt, nd, s_iota, arr_iota)
                })
            })
            .collect::<Vec<_>>()
            .into_iter()
            .map(|h| h.join().unwrap())
            .collect()
    });

    // Assert
    assert_eq!(alone_target, "import:fmt");
    assert_eq!(alone_no_dot, "");
    for (tgt, nd, s_iota, arr_iota) in results {
        assert_eq!(tgt, alone_target);
        assert_eq!(nd, alone_no_dot);
        assert_eq!(s_iota, struct_iota_1);
        assert_eq!(arr_iota, slice_iota_1);
    }
}
