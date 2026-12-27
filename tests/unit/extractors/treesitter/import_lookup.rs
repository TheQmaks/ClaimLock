use std::borrow::Cow;
use std::collections::{BTreeMap, HashSet};

use super::ImportLookup;
use crate::extractors::treesitter::local_scopes::LocalImportFrame;

#[test]
fn test_import_lookup_longest_dot_prefix_semantics() {
    // Arrange
    let empty_map = BTreeMap::new();
    let empty = ImportLookup::new(&empty_map);

    let mut dotted_map = BTreeMap::new();
    dotted_map.insert("a".to_owned(), "pkg.a".to_owned());
    dotted_map.insert("a.b".to_owned(), "pkg.a.b".to_owned());
    dotted_map.insert("x.y.z".to_owned(), "pkg.xyz".to_owned());
    let dotted = ImportLookup::new(&dotted_map);

    // Act & Assert
    assert_eq!(empty.longest_dot_prefix(&["a", "b"]), None);
    assert_eq!(
        dotted.longest_dot_prefix(&["a", "b", "c"]),
        Some((2, Cow::Borrowed("pkg.a.b")))
    );
    assert_eq!(
        dotted.longest_dot_prefix(&["a", "other", "c"]),
        Some((1, Cow::Borrowed("pkg.a")))
    );
    assert_eq!(dotted.longest_dot_prefix(&["x", "y"]), None);
    assert_eq!(
        dotted.longest_dot_prefix(&["x", "y", "z", "w"]),
        Some((3, Cow::Borrowed("pkg.xyz")))
    );
    assert_eq!(
        dotted.longest_dot_prefix(&["very_long_unmatched_segment", "b"]),
        None
    );
}

#[test]
fn test_import_lookup_globals_override_enclosing_frames_and_shadowed_blocks_outer() {
    // Arrange
    let mut root = BTreeMap::new();
    root.insert("db".to_owned(), "pkg_real".to_owned());
    root.insert("req".to_owned(), "requests".to_owned());
    let mut outer_map = BTreeMap::new();
    outer_map.insert("db".to_owned(), "pkg_outer".to_owned());
    let outer = LocalImportFrame {
        map: outer_map,
        max_key_bytes: 2,
        max_dot_segments: 1,
        ..LocalImportFrame::default()
    };
    let inner = LocalImportFrame {
        shadowed: HashSet::from(["req".to_owned()]),
        globals: HashSet::from(["db".to_owned()]),
        ..LocalImportFrame::default()
    };
    let frames = [outer, inner];
    let lookup = ImportLookup::new(&root).with_local_scopes(&frames);

    // Act & Assert
    assert_eq!(lookup.get("db"), Some("pkg_real"));
    assert_eq!(lookup.get("req"), None);
    assert!(lookup.is_shadowed("req"));
    assert!(!lookup.is_shadowed("db"));
}

#[test]
fn test_resolve_import_reference_handles_ts_type_query_with_value_shadowing() {
    use super::resolve_import_reference;
    use crate::extractors::languages::{LanguageId, parse_source};

    // Arrange (#13)
    let src = concat!(
        "export type T1 = typeof Foo;\n",
        "export type T2 = typeof NS.Member;\n",
        "export type T3 = typeof Shadowed;\n",
        "export type T4 = typeof LocalShadow;\n",
    );
    let tree = parse_source(LanguageId::TypeScript, src).unwrap();
    let val_map = BTreeMap::new();
    let type_map = BTreeMap::from([
        ("Foo".to_owned(), "./types.Foo".to_owned()),
        ("NS".to_owned(), "./ns".to_owned()),
        ("Shadowed".to_owned(), "./types.Shadowed".to_owned()),
        ("LocalShadow".to_owned(), "./types.LocalShadow".to_owned()),
    ]);
    let type_shadowed = HashSet::new();
    let value_shadowed = HashSet::from(["Shadowed".to_owned()]);
    let local_frame = LocalImportFrame {
        shadowed: HashSet::from(["LocalShadow".to_owned()]),
        ..LocalImportFrame::default()
    };
    let frames = [local_frame];
    let lookup = ImportLookup::new(&val_map)
        .with_js_types(&type_map, &type_shadowed, &value_shadowed)
        .with_local_scopes(&frames);

    let find_ident = |target: &str| {
        let mut stack = vec![tree.root_node()];
        while let Some(n) = stack.pop() {
            if n.kind() == "identifier" && n.utf8_text(src.as_bytes()).ok() == Some(target) {
                return n;
            }
            let mut cur = n.walk();
            stack.extend(n.children(&mut cur));
        }
        panic!("missing {target}");
    };

    // Act & Assert
    assert_eq!(
        resolve_import_reference(
            LanguageId::TypeScript,
            find_ident("Foo"),
            src.as_bytes(),
            lookup
        )
        .as_deref(),
        Some("./types.Foo")
    );
    assert_eq!(
        resolve_import_reference(
            LanguageId::TypeScript,
            find_ident("NS"),
            src.as_bytes(),
            lookup
        )
        .as_deref(),
        Some("./ns")
    );
    assert_eq!(
        resolve_import_reference(
            LanguageId::TypeScript,
            find_ident("Shadowed"),
            src.as_bytes(),
            lookup
        ),
        None
    );
    assert_eq!(
        resolve_import_reference(
            LanguageId::TypeScript,
            find_ident("LocalShadow"),
            src.as_bytes(),
            lookup
        ),
        None
    );
}

#[test]
fn test_import_lookup_pass45_type_export_specifier_root_value_shadow_and_js_multi_targets() {
    use crate::extractors::languages::{LanguageId, parse_source};
    use crate::extractors::treesitter::ParsedSource;
    use crate::extractors::treesitter::import_lookup::resolve_import_reference;

    let src = concat!(
        "import type { Foo } from './types';\n",
        "const Math = { min: () => 1 };\n",
        "var db = require('./db-a.cjs');\n",
        "if (cond) { var db = require('./db-b.cjs'); }\n",
        "export type { Foo as default };\n",
    );
    let tree = parse_source(LanguageId::TypeScript, src).unwrap();
    let parsed = ParsedSource::new(LanguageId::TypeScript, src.to_owned(), tree);
    let lookup = parsed.import_lookup();

    // #46: root `const Math` is reported as shadowed
    assert!(lookup.is_shadowed("Math"));
    assert!(!lookup.is_shadowed("Object"));

    // #23: `db` preserves multi-branch require targets
    assert!(lookup.has_js_multi_imports());
    assert_eq!(
        lookup.js_multi_targets("db"),
        Some(["./db-a.cjs".to_owned(), "./db-b.cjs".to_owned()].as_slice())
    );

    // #22: `Foo` in `export type { Foo as default }` resolves in type namespace
    let root = parsed.root_node();
    let mut stack = vec![root];
    let mut foo_ident = None;
    while let Some(n) = stack.pop() {
        if n.kind() == "export_specifier" {
            foo_ident = n.child_by_field_name("name");
            break;
        }
        let mut cur = n.walk();
        stack.extend(n.named_children(&mut cur));
    }
    let foo = foo_ident.unwrap();
    assert_eq!(
        resolve_import_reference(LanguageId::TypeScript, foo, src.as_bytes(), lookup).as_deref(),
        Some("./types.Foo")
    );
}

#[test]
fn test_python_parenthesized_dotted_receiver_preserves_submodule_import() {
    use crate::extractors::languages::{LanguageId, parse_source};
    use crate::extractors::treesitter::{ParsedSource, extract_from_tree_cached};
    use crate::models::SliceKind;

    // #17: `(urllib).request.urlopen(url)` and `((urllib).request).urlopen(url)` must emit
    // `import:urllib.request`, not degrade to `import:urllib`.
    let src = concat!(
        "import urllib.request\n",
        "import a.b.c\n",
        "def paren_dot(url):\n",
        "    return (urllib).request.urlopen(url)\n",
        "def double_paren_dot(url):\n",
        "    return ((urllib).request).urlopen(url)\n",
        "def triple_paren_dot():\n",
        "    return (((a)).b).c.run()\n",
    );
    let tree = parse_source(LanguageId::Python, src).unwrap();
    let parsed = ParsedSource::new(LanguageId::Python, src.to_owned(), tree);

    for sel in ["paren_dot", "double_paren_dot"] {
        let deps = extract_from_tree_cached(&parsed, Some(sel), SliceKind::Deps, sel)
            .unwrap()
            .canonical;
        assert_eq!(
            deps, "call:urllib.request.urlopen\nimport:urllib.request",
            "{sel} dropped submodule import precision: {deps}"
        );
    }
    let triple = extract_from_tree_cached(
        &parsed,
        Some("triple_paren_dot"),
        SliceKind::Deps,
        "triple_paren_dot",
    )
    .unwrap()
    .canonical;
    assert_eq!(triple, "call:a.b.c.run\nimport:a.b.c");
}
