use std::fmt::Write;
use std::fs;
use std::sync::Arc;
use std::time::Instant;

use tempfile::TempDir;

use super::super::{
    LanguageId, MAX_IMPORT_BYTES, MAX_IMPORT_EXPANSIONS, build_cached_symbol_index,
    extract_imports, node_text, parse_source,
};
use crate::errors::ClaimLockError;
use crate::extractors::ExtractorRegistry;
use crate::models::{IssueKind, SliceKind};

#[test]
fn test_go_multi_name_const_and_var_specs_pair_individual_values() {
    // Arrange
    let src = concat!(
        "package p\n",
        "const A, B = \"alpha\", \"beta\"\n",
        "var X, Y = 10, 20\n",
    );
    let tree = parse_source(LanguageId::Go, src).unwrap();
    let root = tree.root_node();

    // Act
    let symbols = build_cached_symbol_index(LanguageId::Go, root, src.as_bytes());
    let val_text = |key: &str| {
        let sym = symbols.get(key).unwrap()[0].resolve(root).unwrap();
        node_text(sym.value_node.unwrap(), src.as_bytes())
    };

    // Assert
    assert_eq!(val_text("A"), "\"alpha\"");
    assert_eq!(val_text("B"), "\"beta\"");
    assert_eq!(val_text("X"), "10");
    assert_eq!(val_text("Y"), "20");
}

#[test]
fn test_go_single_and_multi_const_values_have_consistent_node_kind_and_tuple_unpack_has_none() {
    // Arrange
    let src = concat!(
        "package p\n",
        "const Single = \"alpha\"\n",
        "const MultiA, MultiB = \"alpha\", \"beta\"\n",
        "var PairA, PairB = pair()\n",
    );
    let tree = parse_source(LanguageId::Go, src).unwrap();
    let root = tree.root_node();

    // Act
    let symbols = build_cached_symbol_index(LanguageId::Go, root, src.as_bytes());

    // Assert
    let single_val = symbols.get("Single").unwrap()[0]
        .resolve(root)
        .unwrap()
        .value_node
        .unwrap();
    let multi_val = symbols.get("MultiA").unwrap()[0]
        .resolve(root)
        .unwrap()
        .value_node
        .unwrap();
    assert_eq!(single_val.kind(), multi_val.kind());
    assert_eq!(node_text(single_val, src.as_bytes()), "\"alpha\"");
    assert!(
        symbols.get("PairA").unwrap()[0]
            .resolve(root)
            .unwrap()
            .value_node
            .is_none()
    );
    assert!(
        symbols.get("PairB").unwrap()[0]
            .resolve(root)
            .unwrap()
            .value_node
            .is_none()
    );
}

#[test]
fn test_go_v2_semantic_import_and_gopkg_default_package_names() {
    // Arrange
    let src = concat!(
        "package p\n",
        "import (\n",
        "    \"github.com/jackc/pgx/v5\"\n",
        "    \"gopkg.in/yaml.v3\"\n",
        "    \"k8s.io/api/core/v1\"\n",
        "    _ \"github.com/lib/pq\"\n",
        ")\n",
    );
    let tree = parse_source(LanguageId::Go, src).unwrap();

    // Act
    let (map, all) = extract_imports(LanguageId::Go, tree.root_node(), src.as_bytes());

    // Assert
    assert_eq!(
        map.get("pgx").map(String::as_str),
        Some("github.com/jackc/pgx/v5")
    );
    assert_eq!(
        map.get("yaml").map(String::as_str),
        Some("gopkg.in/yaml.v3")
    );
    assert_eq!(
        map.get("v1").map(String::as_str),
        Some("k8s.io/api/core/v1")
    );
    assert!(!map.contains_key("_"));
    assert!(all.contains("github.com/lib/pq"));
}

#[test]
fn test_go_indexes_preceding_compiler_directives_across_blank_lines_but_stops_at_block_comments() {
    // Arrange
    let src = concat!(
        "package p\n\n",
        "//go:noinline\n",
        "func Fast() {}\n\n",
        "//go:generate stringer -type=Mode\n",
        "type Mode int\n\n",
        "//go:noinline\n",
        "func (m Mode) String() string { return \"\" }\n\n",
        "//go:embed a.txt\n",
        "// doc between directive and var\n",
        "//go:embed b.txt\n",
        "var Bundle []byte\n\n",
        "var (\n",
        "    First = 1 //go:embed trailing-bogus\n",
        "    //go:embed c.txt\n",
        "    Second []byte\n",
        "    Third string\n",
        ")\n\n",
        "//go:embed gap.txt\n\n",
        "var AfterGap []byte\n\n",
        "//export GoCallback\n",
        "func GoCallback() {}\n\n",
        "//go:embed blocked.txt\n",
        "/* block comment breaks directive attachment */\n",
        "var AfterBlock []byte\n",
    );
    let tree = parse_source(LanguageId::Go, src).unwrap();

    // Act
    let root = tree.root_node();
    let symbols = build_cached_symbol_index(LanguageId::Go, root, src.as_bytes());
    let prefixes = |key: &str| -> Vec<&str> {
        symbols.get(key).unwrap()[0]
            .resolve(root)
            .unwrap()
            .prefix_nodes
            .iter()
            .map(|&n| node_text(n, src.as_bytes()).trim())
            .collect()
    };

    // Assert
    assert_eq!(prefixes("Fast"), vec!["//go:noinline"]);
    assert_eq!(prefixes("Mode"), vec!["//go:generate stringer -type=Mode"]);
    assert_eq!(prefixes("Mode.String"), vec!["//go:noinline"]);
    assert_eq!(
        prefixes("Bundle"),
        vec!["//go:embed a.txt", "//go:embed b.txt"]
    );
    let empty: Vec<&str> = Vec::new();
    assert_eq!(prefixes("First"), empty);
    assert_eq!(prefixes("Second"), vec!["//go:embed c.txt"]);
    assert_eq!(prefixes("Third"), empty);
    assert_eq!(prefixes("AfterGap"), vec!["//go:embed gap.txt"]);
    assert_eq!(prefixes("GoCallback"), vec!["//export GoCallback"]);
    assert_eq!(prefixes("AfterBlock"), empty);
}

#[test]
fn test_go_grouped_declarations_do_not_leak_outer_directives_to_specs() {
    // Arrange
    let src = concat!(
        "package p\n\n",
        "//go:generate outer-var\n",
        "var (\n",
        "    //go:embed inner.txt\n",
        "    First []byte\n",
        "    Second int\n",
        ")\n\n",
        "//go:generate outer-const\n",
        "const (\n",
        "    Alpha = 1\n",
        ")\n\n",
        "//go:generate outer-type\n",
        "type (\n",
        "    Foo int\n",
        ")\n",
    );
    let tree = parse_source(LanguageId::Go, src).unwrap();

    // Act
    let root = tree.root_node();
    let symbols = build_cached_symbol_index(LanguageId::Go, root, src.as_bytes());
    let prefixes = |key: &str| -> Vec<&str> {
        symbols.get(key).unwrap()[0]
            .resolve(root)
            .unwrap()
            .prefix_nodes
            .iter()
            .map(|&n| node_text(n, src.as_bytes()).trim())
            .collect()
    };

    // Assert
    let empty: Vec<&str> = Vec::new();
    assert_eq!(prefixes("First"), vec!["//go:embed inner.txt"]);
    assert_eq!(prefixes("Second"), empty);
    assert_eq!(prefixes("Alpha"), empty);
    assert_eq!(prefixes("Foo"), empty);
}

#[test]
fn test_go_iota_continuations_and_tuple_value_diagnostic() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let v1_f = dir.path().join("enum_v1.go");
    let v2_f = dir.path().join("enum_v2.go");
    fs::write(
        &v1_f,
        concat!(
            "package merge\n",
            "const (\n",
            "    Merge = iota\n",
            "    Rebase\n",
            "    Squash\n",
            ")\n",
            "const (\n",
            "    _ = iota\n",
            "    KB = 1 << (10 * iota)\n",
            "    MB\n",
            ")\n",
            "const (\n",
            "    SameA = \"same\"\n",
            "    SameB\n",
            ")\n",
            "var PairA, _ = makePair()\n",
        ),
    )
    .unwrap();
    fs::write(
        &v2_f,
        concat!(
            "package merge\n",
            "const (\n",
            "    Merge = iota\n",
            "    FastForward\n",
            "    Rebase\n",
            "    Squash\n",
            ")\n",
        ),
    )
    .unwrap();
    let mut reg = ExtractorRegistry::new();
    let mut get = |rel: &str, sel: &str, slice: SliceKind| {
        reg.extract(dir.path(), rel, Some(sel), slice).unwrap()
    };

    // Act
    let merge_v1 = get("enum_v1.go", "Merge", SliceKind::Value);
    let rebase_v1 = get("enum_v1.go", "Rebase", SliceKind::Value);
    let squash_v1 = get("enum_v1.go", "Squash", SliceKind::Value);
    let squash_v2 = get("enum_v2.go", "Squash", SliceKind::Value);
    let kb = get("enum_v1.go", "KB", SliceKind::Value);
    let mb = get("enum_v1.go", "MB", SliceKind::Value);
    let same_a = get("enum_v1.go", "SameA", SliceKind::Value);
    let same_b = get("enum_v1.go", "SameB", SliceKind::Value);
    let squash_body_v1 = get("enum_v1.go", "Squash", SliceKind::Body);
    let squash_body_v2 = get("enum_v2.go", "Squash", SliceKind::Body);
    let squash_sig_v1 = get("enum_v1.go", "Squash", SliceKind::Signature);
    let squash_sig_v2 = get("enum_v2.go", "Squash", SliceKind::Signature);
    let tuple_err = reg.extract(dir.path(), "enum_v1.go", Some("PairA"), SliceKind::Value);

    // Assert
    assert_ne!(merge_v1.sig, rebase_v1.sig);
    assert_ne!(rebase_v1.sig, squash_v1.sig);
    assert_ne!(
        squash_v1.sig, squash_v2.sig,
        "inserting enum member before Squash must drift Squash (value)"
    );
    assert_ne!(kb.sig, mb.sig);
    assert_eq!(same_a.sig, same_b.sig);
    assert!(matches!(
        tuple_err,
        Err(ClaimLockError::TargetResolution {
            kind: IssueKind::UnsupportedSlice,
            ref detail,
            ..
        }) if detail.contains("tuple")
    ));
    // Default `(body)` and `(signature)` slices must also drift on Go `iota` shifts
    assert_ne!(squash_body_v1.sig, squash_body_v2.sig);
    assert_ne!(squash_sig_v1.sig, squash_sig_v2.sig);
}

#[test]
fn test_go_iota_inherited_syntax_error_fails_closed() {
    let dir = TempDir::new().unwrap();
    let broken_go = dir.path().join("broken_const.go");
    fs::write(&broken_go, "package p\nconst (\n    A = iota +\n    B\n)\n").unwrap();
    let broken_res = ExtractorRegistry::new().extract(
        dir.path(),
        "broken_const.go",
        Some("B"),
        SliceKind::Value,
    );
    assert!(matches!(
        broken_res,
        Err(ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ..
        })
    ));
}

#[test]
fn test_go_directives_share_arc_across_multi_declarator_const_and_var() {
    // Arrange: 2,000 `//go:x` directives preceding multi-declarator `const` and `var`
    let mut src = String::from("package p\n");
    for _ in 0..2_000 {
        src.push_str("//go:x\n");
    }
    let const_names = (0..1_000)
        .map(|i| format!("C{i}"))
        .collect::<Vec<_>>()
        .join(", ");
    let const_vals = (0..1_000)
        .map(|i| i.to_string())
        .collect::<Vec<_>>()
        .join(", ");
    writeln!(src, "const {const_names} = {const_vals}").unwrap();
    src.push('\n');
    for _ in 0..2_000 {
        src.push_str("//go:y\n");
    }
    let var_names = (0..1_000)
        .map(|i| format!("V{i}"))
        .collect::<Vec<_>>()
        .join(", ");
    let var_vals = (0..1_000)
        .map(|i| i.to_string())
        .collect::<Vec<_>>()
        .join(", ");
    writeln!(src, "var {var_names} = {var_vals}").unwrap();
    let tree = parse_source(LanguageId::Go, &src).unwrap();

    // Act
    let symbols = build_cached_symbol_index(LanguageId::Go, tree.root_node(), src.as_bytes());

    // Assert
    let c0 = &symbols.get("C0").unwrap()[0];
    let c999 = &symbols.get("C999").unwrap()[0];
    let v0 = &symbols.get("V0").unwrap()[0];
    let v999 = &symbols.get("V999").unwrap()[0];
    assert_eq!(c0.prefix_nodes.len(), 2_000);
    assert_eq!(v0.prefix_nodes.len(), 2_000);
    assert!(Arc::ptr_eq(&c0.prefix_nodes, &c999.prefix_nodes));
    assert!(Arc::ptr_eq(&v0.prefix_nodes, &v999.prefix_nodes));
}

#[test]
fn test_go_const_continuations_precompute_iota_linearly() {
    // Arrange: large RHS expression inherited across 1,500 continuation lines (non-iota)
    // plus an iota block verifying per-spec iota indices remain exact.
    let args = vec!["1"; 1_000].join(", ");
    let mut src = format!("package p\nconst (\n    A0 = f({args})\n");
    for i in 1..=1_500 {
        writeln!(src, "    A{i}").unwrap();
    }
    src.push_str(")\nconst (\n    I0 = g(");
    src.push_str(&args);
    src.push_str(", iota)\n");
    for i in 1..=50 {
        writeln!(src, "    I{i}").unwrap();
    }
    src.push_str(")\n");
    let tree = parse_source(LanguageId::Go, &src).unwrap();
    let root = tree.root_node();

    // Act
    let start = Instant::now();
    let symbols = build_cached_symbol_index(LanguageId::Go, root, src.as_bytes());
    let elapsed = start.elapsed();

    // Assert
    assert!(
        elapsed.as_millis() < 500,
        "const continuation indexing took {elapsed:?}, expected <500ms"
    );
    let a1500 = symbols.get("A1500").unwrap()[0].resolve(root).unwrap();
    let i50 = symbols.get("I50").unwrap()[0].resolve(root).unwrap();
    assert!(a1500.value_node.is_some());
    assert_eq!(a1500.go_iota_index, None);
    assert!(i50.value_node.is_some());
    assert_eq!(i50.go_iota_index, Some(50));
}

#[test]
fn test_go_imports_enforce_shared_expansion_and_byte_budgets() {
    // Arrange: expansion-cap input exceeding MAX_IMPORT_EXPANSIONS
    let mut exp_src = String::from("package p\nimport (\n");
    for i in 0..(MAX_IMPORT_EXPANSIONS + 200) {
        writeln!(exp_src, "\t\"example.com/pkg/p{i}\"").unwrap();
    }
    exp_src.push_str(")\n");
    let exp_tree = parse_source(LanguageId::Go, &exp_src).unwrap();

    // Arrange: byte-cap inputs (single oversized path + cumulative 10 KiB paths)
    let huge_src = format!(
        "package p\nimport \"example.com/{}/big\"\n",
        "a".repeat(MAX_IMPORT_BYTES)
    );
    let huge_tree = parse_source(LanguageId::Go, &huge_src).unwrap();

    let pad = "a".repeat(10_000);
    let mut cum_src = String::from("package p\nimport (\n");
    for i in 0..40 {
        writeln!(cum_src, "\t\"p/{pad}/m{i}\"").unwrap();
    }
    cum_src.push_str(")\n");
    let cum_tree = parse_source(LanguageId::Go, &cum_src).unwrap();

    // Act
    let (exp_map, exp_all) =
        extract_imports(LanguageId::Go, exp_tree.root_node(), exp_src.as_bytes());
    let (huge_map, huge_all) =
        extract_imports(LanguageId::Go, huge_tree.root_node(), huge_src.as_bytes());
    let (cum_map, cum_all) =
        extract_imports(LanguageId::Go, cum_tree.root_node(), cum_src.as_bytes());

    // Assert
    assert_eq!(exp_all.len(), MAX_IMPORT_EXPANSIONS);
    assert_eq!(exp_map.len(), MAX_IMPORT_EXPANSIONS);
    assert!(huge_all.is_empty());
    assert!(huge_map.is_empty());
    assert!(!cum_all.is_empty() && cum_all.len() < 40);
    assert_eq!(cum_map.len(), cum_all.len());
    let stored_bytes: usize = cum_all.iter().map(String::len).sum::<usize>()
        + cum_map
            .iter()
            .map(|(k, v)| k.len() + v.len())
            .sum::<usize>();
    assert!(stored_bytes <= MAX_IMPORT_BYTES);
}

#[test]
fn test_go_const_continuations_inherit_type_and_reset_on_untyped_rhs() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let v1_src = concat!(
        "package auth\n",
        "type Role int\n",
        "type Other int\n",
        "const (\n",
        "    Admin Role = iota\n",
        "    Guest\n",
        "    Reset = 10\n",
        "    AfterReset\n",
        ")\n",
    );
    let v2_src = v1_src.replace("Admin Role = iota", "Admin Other = iota");
    fs::write(dir.path().join("roles_v1.go"), v1_src).unwrap();
    fs::write(dir.path().join("roles_v2.go"), &v2_src).unwrap();

    let tree = parse_source(LanguageId::Go, v1_src).unwrap();
    let root = tree.root_node();
    let symbols = build_cached_symbol_index(LanguageId::Go, root, v1_src.as_bytes());
    let type_text = |key: &str| {
        symbols.get(key).unwrap()[0]
            .resolve(root)
            .unwrap()
            .go_type_node
            .map(|n| node_text(n, v1_src.as_bytes()))
    };
    assert_eq!(type_text("Admin"), None);
    assert_eq!(type_text("Guest"), Some("Role"));
    assert_eq!(type_text("Reset"), None);
    assert_eq!(type_text("AfterReset"), None);

    let mut reg = ExtractorRegistry::new();
    let mut get = |rel: &str, sel: &str, slice: SliceKind| {
        reg.extract(dir.path(), rel, Some(sel), slice).unwrap()
    };

    // Act
    let guest_body_v1 = get("roles_v1.go", "Guest", SliceKind::Body);
    let guest_body_v2 = get("roles_v2.go", "Guest", SliceKind::Body);
    let guest_sig_v1 = get("roles_v1.go", "Guest", SliceKind::Signature);
    let guest_sig_v2 = get("roles_v2.go", "Guest", SliceKind::Signature);
    let after_body_v1 = get("roles_v1.go", "AfterReset", SliceKind::Body);
    let after_body_v2 = get("roles_v2.go", "AfterReset", SliceKind::Body);
    let after_sig_v1 = get("roles_v1.go", "AfterReset", SliceKind::Signature);
    let after_sig_v2 = get("roles_v2.go", "AfterReset", SliceKind::Signature);

    // Assert
    assert_ne!(guest_body_v1.sig, guest_body_v2.sig);
    assert_ne!(guest_sig_v1.sig, guest_sig_v2.sig);
    assert_eq!(
        guest_body_v1.snapshot.as_deref(),
        Some("Guest /* Role = iota (iota = 1) */")
    );
    assert_eq!(
        guest_body_v2.snapshot.as_deref(),
        Some("Guest /* Other = iota (iota = 1) */")
    );
    assert_eq!(
        guest_sig_v1.snapshot.as_deref(),
        Some("Guest /* Role = iota (iota = 1) */")
    );
    assert_eq!(
        guest_sig_v2.snapshot.as_deref(),
        Some("Guest /* Other = iota (iota = 1) */")
    );
    assert_eq!(after_body_v1.sig, after_body_v2.sig);
    assert_eq!(after_sig_v1.sig, after_sig_v2.sig);
    assert_eq!(
        after_body_v1.snapshot.as_deref(),
        Some("AfterReset /* = 10 */")
    );
    assert_eq!(
        after_sig_v1.snapshot.as_deref(),
        Some("AfterReset /* = 10 */")
    );
}

#[test]
fn test_go_const_continuations_non_iota_and_qualified_import_alias() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let v1_src = concat!(
        "package auth\n",
        "import t1 \"time\"\n",
        "type Role int\n",
        "type Other int\n",
        "const (\n",
        "    FixedA Role = 1\n",
        "    FixedB\n",
        ")\n",
        "const (\n",
        "    DurA t1.Duration = iota\n",
        "    DurB\n",
        ")\n",
    );
    let v2_src = concat!(
        "package auth\n",
        "import t2 \"time\"\n",
        "type Role int\n",
        "type Other int\n",
        "const (\n",
        "    FixedA Other = 1\n",
        "    FixedB\n",
        ")\n",
        "const (\n",
        "    DurA t2.Duration = iota\n",
        "    DurB\n",
        ")\n",
    );
    fs::write(dir.path().join("typed_v1.go"), v1_src).unwrap();
    fs::write(dir.path().join("typed_v2.go"), v2_src).unwrap();
    let mut reg = ExtractorRegistry::new();
    let mut get = |rel: &str, sel: &str, slice: SliceKind| {
        reg.extract(dir.path(), rel, Some(sel), slice).unwrap()
    };

    // Act
    let fixed_body_v1 = get("typed_v1.go", "FixedB", SliceKind::Body);
    let fixed_body_v2 = get("typed_v2.go", "FixedB", SliceKind::Body);
    let fixed_sig_v1 = get("typed_v1.go", "FixedB", SliceKind::Signature);
    let fixed_sig_v2 = get("typed_v2.go", "FixedB", SliceKind::Signature);
    let dur_sig_v1 = get("typed_v1.go", "DurB", SliceKind::Signature);
    let dur_sig_v2 = get("typed_v2.go", "DurB", SliceKind::Signature);

    // Assert
    assert_ne!(fixed_body_v1.sig, fixed_body_v2.sig);
    assert_ne!(fixed_sig_v1.sig, fixed_sig_v2.sig);
    assert_eq!(
        fixed_body_v1.snapshot.as_deref(),
        Some("FixedB /* Role = 1 */")
    );
    assert_eq!(
        fixed_body_v2.snapshot.as_deref(),
        Some("FixedB /* Other = 1 */")
    );
    assert_eq!(
        fixed_sig_v1.snapshot.as_deref(),
        Some("FixedB /* Role = 1 */")
    );
    assert_eq!(dur_sig_v1.sig, dur_sig_v2.sig);
}

#[test]
fn test_go_single_line_inline_comments_index_in_linear_time() {
    // Arrange: single-line Go files with thousands of inline `/**/` comments before specs/funcs
    let mut single_line_vars = String::from("package p;var(");
    for idx in 0..8_000 {
        write!(single_line_vars, "a{idx}=0;/**/").unwrap();
    }
    single_line_vars.push(')');

    let mut single_line_funcs = String::from("package p;");
    for idx in 0..4_000 {
        write!(single_line_funcs, "func f{idx}(){{}};/**/").unwrap();
    }

    let var_tree = parse_source(LanguageId::Go, &single_line_vars).unwrap();
    let func_tree = parse_source(LanguageId::Go, &single_line_funcs).unwrap();

    // Act
    let start = Instant::now();
    let var_syms = build_cached_symbol_index(
        LanguageId::Go,
        var_tree.root_node(),
        single_line_vars.as_bytes(),
    );
    let func_syms = build_cached_symbol_index(
        LanguageId::Go,
        func_tree.root_node(),
        single_line_funcs.as_bytes(),
    );
    let elapsed = start.elapsed();

    // Assert: linear-time indexing with zero bogus directives from inline block comments
    assert_eq!(var_syms.len(), 8_000);
    assert_eq!(func_syms.len(), 4_000);
    assert_eq!(
        var_syms.get("a7999").unwrap()[0]
            .resolve(var_tree.root_node())
            .unwrap()
            .prefix_nodes
            .len(),
        0
    );
    assert!(
        elapsed < std::time::Duration::from_millis(500),
        "single-line Go directive scan regressed to quadratic time: {elapsed:?}"
    );
}

#[test]
fn test_go_leading_utf8_bom_preserves_line_one_compiler_directives() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let plain_src = "//go:noinline\nfunc Foo() {}\n";
    let bom_src = "\u{FEFF}//go:noinline\nfunc Foo() {}\n";
    fs::write(dir.path().join("plain.go"), plain_src).unwrap();
    fs::write(dir.path().join("bom.go"), bom_src).unwrap();
    let mut reg = ExtractorRegistry::new();

    // Act: both full ExtractorRegistry and direct symbol indexing on BOM bytes
    let plain_ev = reg
        .extract(dir.path(), "plain.go", Some("Foo"), SliceKind::Signature)
        .unwrap();
    let bom_ev = reg
        .extract(dir.path(), "bom.go", Some("Foo"), SliceKind::Signature)
        .unwrap();
    let raw_tree = parse_source(LanguageId::Go, bom_src).unwrap();
    let raw_syms =
        build_cached_symbol_index(LanguageId::Go, raw_tree.root_node(), bom_src.as_bytes());
    let raw_prefixes = raw_syms.get("Foo").unwrap()[0]
        .resolve(raw_tree.root_node())
        .unwrap()
        .prefix_nodes
        .len();

    // Assert
    assert_eq!(bom_ev.sig, plain_ev.sig);
    assert_eq!(
        bom_ev.snapshot.as_deref(),
        Some("//go:noinline\nfunc Foo()")
    );
    assert_eq!(raw_prefixes, 1);
}

#[test]
fn test_go_plus_build_directive_accepts_zero_or_multiple_spaces_and_tabs() {
    // Arrange (M12)
    let dir = TempDir::new().unwrap();
    for (name, v1, v2) in [
        (
            "nospace",
            "//+build linux\n\npackage p\n",
            "//+build windows\n\npackage p\n",
        ),
        (
            "twospace",
            "//  +build linux\n\npackage p\n",
            "//  +build windows\n\npackage p\n",
        ),
        (
            "tab",
            "//\t+build linux\n\npackage p\n",
            "//\t+build windows\n\npackage p\n",
        ),
    ] {
        let p1 = dir.path().join(format!("{name}_1.go"));
        let p2 = dir.path().join(format!("{name}_2.go"));
        fs::write(&p1, v1).unwrap();
        fs::write(&p2, v2).unwrap();
        let mut reg = ExtractorRegistry::new();

        // Act
        let e1 = reg
            .extract(dir.path(), &format!("{name}_1.go"), None, SliceKind::Body)
            .unwrap();
        let e2 = reg
            .extract(dir.path(), &format!("{name}_2.go"), None, SliceKind::Body)
            .unwrap();

        // Assert
        assert_ne!(
            e1.sig, e2.sig,
            "{name} +build tag change must drift whole-file (body)"
        );
    }
}

#[test]
fn test_go_shadowed_iota_prevents_false_stale_across_const_insertions() {
    // Arrange (Pass 41 #4): package-level `const iota = 99` and same-block `iota = 5`
    let dir = TempDir::new().unwrap();
    let shadowed_v1 = concat!(
        "package p\nconst iota = 99\n",
        "const (\n    X = iota\n    Y\n    Z = iota + 1\n)\n",
    );
    let shadowed_v2 = concat!(
        "package p\nconst iota = 99\n",
        "const (\n    W = 123\n    X = iota\n    Y\n    Z = iota + 1\n)\n",
    );
    let same_block = "package p\nconst (\n    iota = 5\n    A = iota\n    B\n)\n";
    fs::write(dir.path().join("v1.go"), shadowed_v1).unwrap();
    fs::write(dir.path().join("v2.go"), shadowed_v2).unwrap();
    fs::write(dir.path().join("same_block.go"), same_block).unwrap();
    let mut reg = ExtractorRegistry::new();

    // Act & Assert: inserting `W = 123` before `X` does NOT drift X, Y, Z in Value/Body/Signature
    for sel in ["X", "Y", "Z"] {
        for slice in [SliceKind::Value, SliceKind::Body, SliceKind::Signature] {
            let e1 = reg.extract(dir.path(), "v1.go", Some(sel), slice).unwrap();
            let e2 = reg.extract(dir.path(), "v2.go", Some(sel), slice).unwrap();
            assert_eq!(
                e1.sig, e2.sig,
                "{sel} ({slice}) falsely drifted on shadowed iota"
            );
            let snap = e1.snapshot.as_deref().unwrap_or("");
            assert!(
                !snap.contains("iota =") && !snap.contains("/* = 0") && !snap.contains("/* = 1"),
                "{sel} ({slice}) fabricated iota index annotation: {snap:?}"
            );
        }
    }
    assert_eq!(
        reg.extract(dir.path(), "v1.go", Some("X"), SliceKind::Value)
            .unwrap()
            .snapshot
            .as_deref(),
        Some("iota")
    );
    assert_eq!(
        reg.extract(dir.path(), "v1.go", Some("Y"), SliceKind::Body)
            .unwrap()
            .snapshot
            .as_deref(),
        Some("Y /* = iota */")
    );
    assert_eq!(
        reg.extract(dir.path(), "v1.go", Some("Z"), SliceKind::Value)
            .unwrap()
            .snapshot
            .as_deref(),
        Some("iota + 1")
    );
    let a_val = reg
        .extract(dir.path(), "same_block.go", Some("A"), SliceKind::Value)
        .unwrap();
    let b_val = reg
        .extract(dir.path(), "same_block.go", Some("B"), SliceKind::Value)
        .unwrap();
    assert_eq!(a_val.sig, b_val.sig);
    assert_eq!(a_val.snapshot.as_deref(), Some("iota"));
}

#[test]
fn test_go_iota_shadowing_matrix_and_unshadowed_negative_controls() {
    // Arrange (Pass 41 #4): all file/package shadowing forms + negative controls
    let shadowed_cases = [
        (
            "declared_after",
            "package p\nconst (\n    A = iota\n    B\n)\nconst iota = 99\n",
        ),
        (
            "import_alias",
            "package p\nimport iota \"math\"\nconst (\n    A = iota.MaxInt8\n    B\n)\n",
        ),
        (
            "import_default",
            "package p\nimport \"example.com/iota\"\nconst (\n    A = iota.Val\n    B\n)\n",
        ),
        (
            "var_shadow",
            "package p\nimport \"unsafe\"\nvar iota int32\nconst (\n    A = unsafe.Sizeof(iota)\n    B\n)\n",
        ),
        (
            "type_shadow",
            "package p\ntype iota int\nconst (\n    A = iota(5)\n    B\n)\n",
        ),
        (
            "func_shadow",
            "package p\nimport \"unsafe\"\nfunc iota() {}\nconst (\n    A = unsafe.Sizeof(iota)\n    B\n)\n",
        ),
        (
            "field_selector",
            "package p\nimport \"unsafe\"\ntype S struct{ iota int }\nvar s S\nconst (\n    A = unsafe.Offsetof(s.iota)\n    B\n)\n",
        ),
    ];
    let unshadowed_cases = [
        (
            "method_unshadowed",
            "package p\ntype T struct{}\nfunc (T) iota() {}\nconst (\n    A = iota\n    B\n)\n",
        ),
        (
            "pkg_named_iota",
            "package iota\nconst (\n    A = iota\n    B\n)\n",
        ),
    ];

    // Act & Assert: shadowed forms suppress go_iota_index
    for (label, src) in shadowed_cases {
        let tree = parse_source(LanguageId::Go, src).unwrap();
        let root = tree.root_node();
        let syms = build_cached_symbol_index(LanguageId::Go, root, src.as_bytes());
        for sel in ["A", "B"] {
            assert_eq!(
                syms.get(sel).unwrap()[0]
                    .resolve(root)
                    .unwrap()
                    .go_iota_index,
                None,
                "{label}:{sel} unexpectedly got go_iota_index"
            );
        }
    }

    // Act & Assert: negative controls preserve real predeclared `iota` indices
    for (label, src) in unshadowed_cases {
        let tree = parse_source(LanguageId::Go, src).unwrap();
        let root = tree.root_node();
        let syms = build_cached_symbol_index(LanguageId::Go, root, src.as_bytes());
        assert_eq!(
            syms.get("A").unwrap()[0]
                .resolve(root)
                .unwrap()
                .go_iota_index,
            Some(0),
            "{label}:A should keep iota=0"
        );
        assert_eq!(
            syms.get("B").unwrap()[0]
                .resolve(root)
                .unwrap()
                .go_iota_index,
            Some(1),
            "{label}:B should keep iota=1"
        );
    }
}

#[test]
fn test_go_pass42_interpreted_string_escapes_in_imports_and_dot_imports() {
    // Arrange (Pass 42 #8): Go interpreted string escapes (`\xHH`, `\uHHHH`, `\ooo`) in imports
    // decode cleanly while raw string literals stay verbatim.
    let dir = TempDir::new().unwrap();
    let esc_src = concat!(
        "package p\n",
        "import (\n",
        "    \"f\\x6dt\"\n",
        "    a \"i\\157\"\n",
        "    . \"str\\u0069ngs\"\n",
        ")\n",
        "func EscapedImportCall(r a.Reader) {\n",
        "    fmt.Println(ToUpper(\"hi\"))\n",
        "    _ = r\n",
        "}\n",
    );
    let plain_src = concat!(
        "package p\n",
        "import (\n",
        "    \"fmt\"\n",
        "    b \"io\"\n",
        "    . \"strings\"\n",
        ")\n",
        "func EscapedImportCall(r b.Reader) {\n",
        "    fmt.Println(ToUpper(\"hi\"))\n",
        "    _ = r\n",
        "}\n",
    );
    fs::write(dir.path().join("esc.go"), esc_src).unwrap();
    fs::write(dir.path().join("plain.go"), plain_src).unwrap();
    fs::write(dir.path().join("raw.go"), "package p\nimport `f\\x6dt`\n").unwrap();
    let mut reg = ExtractorRegistry::new();

    // Act
    let file_deps = reg
        .extract(dir.path(), "esc.go", None, SliceKind::Deps)
        .unwrap();
    let fn_deps = reg
        .extract(
            dir.path(),
            "esc.go",
            Some("EscapedImportCall"),
            SliceKind::Deps,
        )
        .unwrap();
    let esc_sig = reg
        .extract(
            dir.path(),
            "esc.go",
            Some("EscapedImportCall"),
            SliceKind::Signature,
        )
        .unwrap();
    let plain_sig = reg
        .extract(
            dir.path(),
            "plain.go",
            Some("EscapedImportCall"),
            SliceKind::Signature,
        )
        .unwrap();
    let raw_deps = reg
        .extract(dir.path(), "raw.go", None, SliceKind::Deps)
        .unwrap();

    // Assert
    assert!(
        file_deps.canonical.contains("import:fmt")
            && file_deps.canonical.contains("import:io")
            && file_deps.canonical.contains("import:strings"),
        "escaped file deps not decoded: {:?}",
        file_deps.canonical
    );
    assert!(
        fn_deps.canonical.contains("call:fmt.Println")
            && fn_deps.canonical.contains("import:fmt")
            && fn_deps.canonical.contains("import:io")
            && fn_deps.canonical.contains("import:strings"),
        "escaped fn deps failed: {:?}",
        fn_deps.canonical
    );
    assert_eq!(esc_sig.sig, plain_sig.sig);
    assert_eq!(raw_deps.canonical, "import:f\\x6dt");
}

#[test]
fn test_go_pass42_escaped_iota_package_import_shadows_predeclared_iota() {
    // Arrange (Pass 42 #8): `import "p42r4go/\x69ota"` decodes to `p42r4go/iota` and shadows `iota`
    let dir = TempDir::new().unwrap();
    let src = concat!(
        "package p\n",
        "import (\n",
        "    \"p42r4go/\\x69ota\"\n",
        "    \"unsafe\"\n",
        ")\n",
        "const (\n",
        "    A = unsafe.Sizeof(iota.T(0))\n",
        "    B\n",
        ")\n",
    );
    fs::write(dir.path().join("esc_iota.go"), src).unwrap();
    let mut reg = ExtractorRegistry::new();

    // Act
    let a_deps = reg
        .extract(dir.path(), "esc_iota.go", Some("A"), SliceKind::Deps)
        .unwrap();
    let a_val = reg
        .extract(dir.path(), "esc_iota.go", Some("A"), SliceKind::Value)
        .unwrap();
    let b_val = reg
        .extract(dir.path(), "esc_iota.go", Some("B"), SliceKind::Value)
        .unwrap();

    // Assert
    assert!(
        a_deps.canonical.contains("call:p42r4go/iota.T")
            && a_deps.canonical.contains("import:p42r4go/iota"),
        "escaped iota pkg deps failed: {:?}",
        a_deps.canonical
    );
    assert_eq!(a_val.sig, b_val.sig);
    assert_eq!(a_val.snapshot.as_deref(), Some("unsafe.Sizeof(iota.T(0))"));
}

#[test]
fn test_go_pass42_local_iota_shadows_and_struct_field_keys_do_not_drift() {
    // Arrange (Pass 42 #30): locally shadowed `iota` params, block-local `iota`, nested `const`,
    // and inline/nested/named struct literal field keys must NOT be treated as predeclared `iota`.
    let dir = TempDir::new().unwrap();
    let shadowed_src = concat!(
        "package p\n",
        "import \"unsafe\"\n",
        "type NamedS struct{ iota int }\n",
        "const (\n    ParamA = unsafe.Sizeof(func(iota int) int { return iota })\n    ParamB\n)\n",
        "const (\n    NamedResA = unsafe.Sizeof(func() (iota int) { return iota })\n    NamedResB\n)\n",
        "const (\n    StructKeyA = unsafe.Sizeof(struct{ iota int }{iota: 1})\n    StructKeyB\n)\n",
        "const (\n    SliceStructKeyA = unsafe.Sizeof([]struct{ iota int }{{iota: 1}})\n    SliceStructKeyB\n)\n",
        "const (\n    NamedStructKeyA = unsafe.Sizeof(NamedS{iota: 1})\n    NamedStructKeyB\n)\n",
        "const (\n    ShortDeclA = unsafe.Sizeof(func() int { iota := 1; return iota })\n    ShortDeclB\n)\n",
        "const (\n    NestedConstA = unsafe.Sizeof(func() int {\n        const (\n            x = iota\n            y\n        )\n        return x + y\n    })\n    NestedConstB\n)\n",
    );
    let shifted_src = shadowed_src.replace("\nconst (\n", "\nconst (\n    _ = 123\n");
    fs::write(dir.path().join("shadowed.go"), shadowed_src).unwrap();
    fs::write(dir.path().join("shifted.go"), shifted_src).unwrap();
    let mut reg = ExtractorRegistry::new();

    // Act & Assert: A == B in `(value)` and inserting `_ = 123` never drifts Value/Body/Signature
    for (a, b) in [
        ("ParamA", "ParamB"),
        ("NamedResA", "NamedResB"),
        ("StructKeyA", "StructKeyB"),
        ("SliceStructKeyA", "SliceStructKeyB"),
        ("NamedStructKeyA", "NamedStructKeyB"),
        ("ShortDeclA", "ShortDeclB"),
        ("NestedConstA", "NestedConstB"),
    ] {
        let va = reg
            .extract(dir.path(), "shadowed.go", Some(a), SliceKind::Value)
            .unwrap();
        let vb = reg
            .extract(dir.path(), "shadowed.go", Some(b), SliceKind::Value)
            .unwrap();
        assert_eq!(va.sig, vb.sig, "{a} vs {b} (value) falsely drifted");
        for sel in [a, b] {
            for slice in [SliceKind::Value, SliceKind::Body, SliceKind::Signature] {
                let e1 = reg
                    .extract(dir.path(), "shadowed.go", Some(sel), slice)
                    .unwrap();
                let e2 = reg
                    .extract(dir.path(), "shifted.go", Some(sel), slice)
                    .unwrap();
                assert_eq!(e1.sig, e2.sig, "{sel} ({slice}) drifted after const shift");
                let snap = e1.snapshot.as_deref().unwrap_or("");
                assert!(
                    !snap.contains("iota ="),
                    "{sel} ({slice}) fabricated iota: {snap:?}"
                );
            }
        }
    }
}

#[test]
fn test_go_pass42_unshadowed_iota_in_struct_values_arrays_and_param_types_still_drifts() {
    // Arrange (Pass 42 #30 negative controls)
    let dir = TempDir::new().unwrap();
    let real_src = concat!(
        "package p\n",
        "import \"unsafe\"\n",
        "const (\n    StructValA = unsafe.Sizeof(struct{ iota int }{iota: iota})\n    StructValB\n)\n",
        "const (\n    ArrLenA = len([...]int{iota: 1})\n    ArrLenB\n)\n",
        "const (\n    ParamTypeA = unsafe.Sizeof(func(x [iota]int, iota int) int { return iota })\n    ParamTypeB\n)\n",
        "const (\n    ShortRhsA = unsafe.Sizeof(func() int { iota := iota; return iota })\n    ShortRhsB\n)\n",
    );
    fs::write(dir.path().join("real.go"), real_src).unwrap();
    let mut reg = ExtractorRegistry::new();

    // Act & Assert
    for (a, b) in [
        ("StructValA", "StructValB"),
        ("ArrLenA", "ArrLenB"),
        ("ParamTypeA", "ParamTypeB"),
        ("ShortRhsA", "ShortRhsB"),
    ] {
        let ea = reg
            .extract(dir.path(), "real.go", Some(a), SliceKind::Value)
            .unwrap();
        let eb = reg
            .extract(dir.path(), "real.go", Some(b), SliceKind::Value)
            .unwrap();
        assert_ne!(
            ea.sig, eb.sig,
            "{a} vs {b} should drift for predeclared iota"
        );
    }
}

#[test]
fn test_go_pass44_generic_type_arg_unary_operator_and_v2_plus_segment() {
    // Arrange (Pass 44 #22 + v+2 note)
    let dir = TempDir::new().unwrap();
    let src = concat!(
        "package p\n",
        "import \"example.com/vp/v+2\"\n",
        "func FPtr[T any](x T) {}\n",
        "func UsePtr() { FPtr[*int](nil) }\n",
        "func UseNeg(h []func(int), i int) { h[-i](1) }\n",
        "func UseNot(m []func(int), b bool) { m[!b](1) }\n",
        "func UseChan(h []func(int), ch chan int) { h[<-ch](1) }\n",
        "func UseUnrelated() { vp.Call() }\n",
    );
    fs::write(dir.path().join("u.go"), src).unwrap();
    let mut reg = ExtractorRegistry::new();
    let mut deps_of = |sel: &str| {
        reg.extract(dir.path(), "u.go", Some(sel), SliceKind::Deps)
            .unwrap()
            .canonical
    };
    let tree = parse_source(LanguageId::Go, src).unwrap();
    let (map, _) = extract_imports(LanguageId::Go, tree.root_node(), src.as_bytes());

    // Act & Assert: only unary `*` is a generic pointer type argument
    assert!(deps_of("UsePtr").contains("call:FPtr"));
    assert!(!deps_of("UseNeg").contains("call:h"));
    assert!(!deps_of("UseNot").contains("call:m"));
    assert!(!deps_of("UseChan").contains("call:h"));

    // Act & Assert: `v+2` is not a semantic major-version segment
    assert!(!map.contains_key("vp"), "unexpected vp mapping: {map:?}");
    assert_eq!(
        map.get("v+2").map(String::as_str),
        Some("example.com/vp/v+2")
    );
    assert!(!deps_of("UseUnrelated").contains("import:example.com/vp/v+2"));
}

#[test]
fn test_go_pass45_m37_grouped_type_and_var_declarations_shadow_iota() {
    // Arrange (#37): grouped `type ( iota int; ... )` and `var ( iota = 1; ... )` inside
    // a const-initializer function literal must shadow `iota` for subsequent declarations.
    let src_v1 = concat!(
        "package p\n",
        "const (\n",
        "    A = iota\n",
        "    B = func() int {\n",
        "        type (\n",
        "            iota int\n",
        "            x [1]iota\n",
        "        )\n",
        "        var (\n",
        "            iota = 1\n",
        "            y = iota\n",
        "        )\n",
        "        _ = x{}\n",
        "        return y\n",
        "    }()\n",
        ")\n",
    );
    let src_v2 = concat!(
        "package p\n",
        "const (\n",
        "    A = iota\n",
        "    Inserted = iota\n",
        "    B = func() int {\n",
        "        type (\n",
        "            iota int\n",
        "            x [1]iota\n",
        "        )\n",
        "        var (\n",
        "            iota = 1\n",
        "            y = iota\n",
        "        )\n",
        "        _ = x{}\n",
        "        return y\n",
        "    }()\n",
        ")\n",
    );
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("g1.go"), src_v1).unwrap();
    fs::write(dir.path().join("g2.go"), src_v2).unwrap();
    let mut reg = ExtractorRegistry::new();

    // Act
    let b1 = reg
        .extract(dir.path(), "g1.go", Some("B"), SliceKind::Body)
        .unwrap();
    let b2 = reg
        .extract(dir.path(), "g2.go", Some("B"), SliceKind::Body)
        .unwrap();

    // Assert: `B` does not reference outer `iota`, so inserting `Inserted = iota` before `B`
    // must keep `B`'s body signature and canonical text identical.
    assert_eq!(b1.sig, b2.sig);
    assert_eq!(b1.canonical, b2.canonical);
}
