use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use super::bind_cjs_require_pattern;
use crate::extractors::languages::{ImportBudget, LanguageId, parse_source};

#[test]
fn empty_nested_cjs_destructure_patterns_are_charged_to_import_budget() {
    // Arrange: 50 KiB specifier x 2,500 empty `{}` patterns -> must fail closed under ImportBudget
    let long_spec = "a".repeat(50_000);
    let mut pat = String::from("const {");
    for i in 0..2_500usize {
        if i > 0 {
            pat.push(',');
        }
        write!(pat, "p{i}:{{}}").unwrap();
    }
    writeln!(pat, "}} = require(\"{long_spec}\");").unwrap();
    let tree = parse_source(LanguageId::JavaScript, &pat).unwrap();
    let decl = tree.root_node().named_child(0).unwrap();
    let declarator = decl.named_child(0).unwrap();
    let name = declarator.child_by_field_name("name").unwrap();

    // Act
    let (mut map, mut all, mut budget) =
        (BTreeMap::new(), BTreeSet::new(), ImportBudget::default());
    bind_cjs_require_pattern(
        name,
        &long_spec,
        pat.as_bytes(),
        &mut map,
        &mut all,
        &mut budget,
    );

    // Assert
    assert!(budget.is_exhausted());
    assert!(all.is_empty());
}

#[test]
fn nested_array_and_empty_object_cjs_destructuring_retains_member_paths() {
    // Arrange
    let src =
        "const { a, b: [c], d: {} } = require('./mod1');\nconst { e: [f] } = require('./mod2');\n";
    let tree = parse_source(LanguageId::JavaScript, src).unwrap();
    let mut all = BTreeSet::new();
    let mut map = BTreeMap::new();
    let mut budget = ImportBudget::default();

    // Act
    let mut cur = tree.root_node().walk();
    for decl in tree.root_node().named_children(&mut cur) {
        let declarator = decl.named_child(0).unwrap();
        let name = declarator.child_by_field_name("name").unwrap();
        let base = if node_text_contains(declarator, src, "mod1") {
            "./mod1"
        } else {
            "./mod2"
        };
        bind_cjs_require_pattern(name, base, src.as_bytes(), &mut map, &mut all, &mut budget);
    }

    // Assert
    assert!(!budget.is_exhausted());
    assert!(all.contains("./mod1.a"), "{all:?}");
    assert!(all.contains("./mod1.b"), "{all:?}");
    assert!(all.contains("./mod1.d"), "{all:?}");
    assert!(all.contains("./mod2.e"), "{all:?}");
    assert!(!all.contains("./mod2"), "{all:?}");
}

fn node_text_contains(node: tree_sitter::Node<'_>, src: &str, needle: &str) -> bool {
    node.utf8_text(src.as_bytes())
        .is_ok_and(|t| t.contains(needle))
}

#[test]
fn test_js_ts_cjs_pass42_decodes_escaped_pair_pattern_key_and_specifier() {
    use std::collections::{BTreeMap, BTreeSet};

    let src = r#"const { "\u{66}oo": localFoo } = require("./\u{6d}od");"#;
    let tree = parse_source(LanguageId::JavaScript, src).unwrap();
    let decl = tree.root_node().named_child(0).unwrap();
    let declarator = decl.named_child(0).unwrap();
    let pat = declarator.child_by_field_name("name").unwrap();
    let mut map = BTreeMap::new();
    let mut all = BTreeSet::new();
    let mut budget = ImportBudget::default();
    bind_cjs_require_pattern(
        pat,
        "./mod",
        src.as_bytes(),
        &mut map,
        &mut all,
        &mut budget,
    );
    assert_eq!(map.get("localFoo").map(String::as_str), Some("./mod.foo"));
    assert!(all.contains("./mod.foo"));
}

#[test]
fn test_js_ts_pass45_computed_property_name_destructuring() {
    let src = "const { ['run']: runFn, [`stop`]: stopFn, [0]: first, [dyn]: dynVal } = require('./mod.cjs');";
    let tree = parse_source(LanguageId::JavaScript, src).unwrap();
    let root = tree.root_node();
    let decl = root
        .named_child(0)
        .unwrap()
        .named_child(0)
        .unwrap()
        .child_by_field_name("name")
        .unwrap();

    let mut map = BTreeMap::new();
    let mut all = BTreeSet::new();
    let mut budget = ImportBudget::default();
    bind_cjs_require_pattern(
        decl,
        "./mod.cjs",
        src.as_bytes(),
        &mut map,
        &mut all,
        &mut budget,
    );

    assert_eq!(map.get("runFn").map(String::as_str), Some("./mod.cjs.run"));
    assert_eq!(
        map.get("stopFn").map(String::as_str),
        Some("./mod.cjs.stop")
    );
    assert_eq!(map.get("first").map(String::as_str), Some("./mod.cjs.0"));
    assert!(!map.contains_key("dynVal"));
    assert!(all.contains("./mod.cjs.run"));
    assert!(all.contains("./mod.cjs.stop"));
    assert!(all.contains("./mod.cjs.0"));
}
