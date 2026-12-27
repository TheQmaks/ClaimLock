use super::*;
use crate::extractors::languages::{LanguageId, parse_source};

#[test]
fn test_python_imports_extracts_star_and_relative_imports() {
    // Arrange
    let src = "from v1 import *\nfrom ..pkg import helper as h\n";
    let tree = parse_source(LanguageId::Python, src).unwrap();
    let (mut map, mut all, mut budget) =
        (BTreeMap::new(), BTreeSet::new(), ImportBudget::default());

    // Act
    extract_imports(
        tree.root_node(),
        src.as_bytes(),
        &mut map,
        &mut all,
        &mut budget,
    );

    // Assert
    assert!(!budget.is_exhausted());
    assert!(all.contains("v1.*"));
    assert_eq!(map.get("h").map(String::as_str), Some("..pkg.helper"));
}

#[test]
fn test_python_local_def_and_class_imports_populate_file_all_without_polluting_root_map_or_wildcards()
 {
    // Arrange
    let src = concat!(
        "from root_pkg import base\n",
        "def f():\n",
        "    from v1.crypto import verify\n",
        "    from local_star import *\n",
        "    return verify()\n",
        "class C:\n",
        "    from v1 import helper\n",
    );
    let tree = parse_source(LanguageId::Python, src).unwrap();
    let (mut map, mut all, mut budget) =
        (BTreeMap::new(), BTreeSet::new(), ImportBudget::default());

    // Act
    extract_imports(
        tree.root_node(),
        src.as_bytes(),
        &mut map,
        &mut all,
        &mut budget,
    );
    let root_wildcards = extract_python_root_wildcards(tree.root_node(), src.as_bytes());

    // Assert
    assert!(!budget.is_exhausted());
    assert_eq!(map.get("base").map(String::as_str), Some("root_pkg.base"));
    assert!(!map.contains_key("verify"));
    assert!(!map.contains_key("helper"));
    assert!(all.contains("v1.crypto.verify"));
    assert!(all.contains("v1.helper"));
    assert!(all.contains("local_star.*"));
    assert_eq!(root_wildcards, Vec::<String>::new());
}
