use std::fmt::Write;

use super::super::{
    LanguageId, MAX_IMPORT_BYTES, build_cached_symbol_index, extract_imports, parse_source,
};

#[test]
fn test_python_indexes_pep695_generic_type_alias_and_nested_class_members() {
    // Arrange
    let src = concat!(
        "type Point[T] = tuple[T, T]\n",
        "type UserId = int\n",
        "class Worker:\n",
        "    QUEUE = 'orders'\n",
        "    @staticmethod\n",
        "    def run() -> None:\n",
        "        pass\n",
    );
    let tree = parse_source(LanguageId::Python, src).unwrap();

    // Act
    let symbols = build_cached_symbol_index(LanguageId::Python, tree.root_node(), src.as_bytes());

    // Assert
    assert!(symbols.contains_key("Point"));
    assert!(!symbols.contains_key("Point[T]"));
    assert!(symbols.contains_key("UserId"));
    assert!(symbols.contains_key("Worker"));
    assert!(symbols.contains_key("Worker.QUEUE"));
    assert!(symbols.contains_key("Worker.run"));
}

#[test]
fn test_python_extracts_conditional_and_dotted_imports_without_leaking_local_fn_imports() {
    // Arrange
    let src = concat!(
        "from typing import TYPE_CHECKING\n",
        "import urllib.request\n",
        "if TYPE_CHECKING:\n",
        "    from mypy_boto3_sqs import SQSClient\n",
        "try:\n",
        "    import orjson as json_lib\n",
        "except ImportError:\n",
        "    import json as json_lib\n",
        "def local_only():\n",
        "    import secret_mod\n",
    );
    let tree = parse_source(LanguageId::Python, src).unwrap();

    // Act
    let (map, all) = extract_imports(LanguageId::Python, tree.root_node(), src.as_bytes());

    // Assert
    assert_eq!(
        map.get("urllib.request").map(String::as_str),
        Some("urllib.request")
    );
    assert_eq!(map.get("urllib").map(String::as_str), Some("urllib"));
    assert_eq!(
        map.get("SQSClient").map(String::as_str),
        Some("mypy_boto3_sqs.SQSClient")
    );
    assert_eq!(map.get("json_lib").map(String::as_str), Some("json"));
    assert!(all.contains("mypy_boto3_sqs.SQSClient"));
    assert!(all.contains("orjson"));
    assert!(all.contains("json"));
    assert!(!map.contains_key("secret_mod"));
    assert!(all.contains("secret_mod"));
}

#[test]
fn test_python_caps_deep_nested_classes_without_stack_overflow() {
    // Arrange
    let mut src = String::new();
    for depth in 0..80 {
        src.push_str(&"    ".repeat(depth));
        src.push_str("class C:\n");
    }
    src.push_str(&"    ".repeat(80));
    src.push_str("X = 1\n");
    let tree = parse_source(LanguageId::Python, &src).unwrap();

    // Act
    let symbols = build_cached_symbol_index(LanguageId::Python, tree.root_node(), src.as_bytes());

    // Assert
    assert!(symbols.contains_key("C"));
    assert!(symbols.len() <= super::MAX_SYMBOL_NESTING_DEPTH + 2);
}

#[test]
fn test_python_import_from_amplification_bounded_by_import_budget() {
    // Arrange: 100 KB module name fanned out across 1,000 imported specifiers
    let long_mod = "m".repeat(100_000);
    let names = (0..1_000)
        .map(|i| format!("x{i}"))
        .collect::<Vec<_>>()
        .join(", ");
    let src = format!("from {long_mod} import {names}\n");
    let tree = parse_source(LanguageId::Python, &src).unwrap();

    // Act
    let (map, all) = extract_imports(LanguageId::Python, tree.root_node(), src.as_bytes());
    let total_bytes: usize = map.iter().map(|(k, v)| k.len() + v.len()).sum::<usize>()
        + all.iter().map(String::len).sum::<usize>();

    // Assert
    assert!(!all.is_empty());
    assert!(all.len() < 10, "got {} entries", all.len());
    assert!(
        total_bytes <= MAX_IMPORT_BYTES,
        "total bytes {total_bytes} exceeded {MAX_IMPORT_BYTES}"
    );
}

#[test]
fn test_python_long_class_prefix_indexes_members_in_linear_trie_memory() {
    // Arrange: 100 KB class name with 1,500 methods
    let class_name = "C".repeat(100_000);
    let mut src = format!("class {class_name}:\n");
    for i in 0..1_500 {
        writeln!(src, "    def m{i}(self):\n        pass").unwrap();
    }
    let tree = parse_source(LanguageId::Python, &src).unwrap();

    // Act
    let symbols = build_cached_symbol_index(LanguageId::Python, tree.root_node(), src.as_bytes());
    let total_key_bytes: usize = symbols.keys().map(str::len).sum();

    // Assert
    assert!(symbols.contains_key(&class_name));
    assert!(symbols.contains_key(&format!("{class_name}.m0")));
    assert!(symbols.contains_key(&format!("{class_name}.m1499")));
    assert_eq!(symbols.len(), 1_501);
    assert!(
        total_key_bytes < 150_000,
        "trie key bytes {total_key_bytes} should be O(N), not O(N^2)"
    );
}

#[test]
fn test_python_extract_imports_normalizes_whitespace_and_line_continuations() {
    // Arrange
    let src = concat!(
        "import os . path\n",
        "import json . decoder as dec\n",
        "from . . pkg . sub import helper\n",
        "from . import local_mod\n",
    );
    let tree = parse_source(LanguageId::Python, src).unwrap();

    // Act
    let (map, all) = extract_imports(LanguageId::Python, tree.root_node(), src.as_bytes());

    // Assert
    assert_eq!(map.get("os.path").map(String::as_str), Some("os.path"));
    assert_eq!(map.get("dec").map(String::as_str), Some("json.decoder"));
    assert_eq!(
        map.get("helper").map(String::as_str),
        Some("..pkg.sub.helper")
    );
    assert_eq!(map.get("local_mod").map(String::as_str), Some(".local_mod"));
    assert!(
        !all.iter().any(|imp| imp.contains(' ')),
        "whitespace leaked into Python imports: {all:?}"
    );
}

#[test]
fn test_python_extract_imports_captures_future_import_statements() {
    // Arrange
    let src = concat!(
        "from __future__ import annotations\n",
        "from __future__ import (division as div, print_function)\n",
    );
    let tree = parse_source(LanguageId::Python, src).unwrap();

    // Act
    let (map, all) = extract_imports(LanguageId::Python, tree.root_node(), src.as_bytes());

    // Assert
    assert_eq!(
        map.get("annotations").map(String::as_str),
        Some("__future__.annotations")
    );
    assert_eq!(
        map.get("div").map(String::as_str),
        Some("__future__.division")
    );
    assert_eq!(
        map.get("print_function").map(String::as_str),
        Some("__future__.print_function")
    );
    assert!(all.contains("__future__.annotations"));
    assert!(all.contains("__future__.division"));
    assert!(all.contains("__future__.print_function"));
}

#[test]
fn test_python_rebindings_trigger_ambiguous_target() {
    // Arrange: augmented assignment, tuple unpacking, chained assignment, and conditional rebinding
    let cases = [
        ("TIMEOUT = 30\nTIMEOUT += 100\n", "TIMEOUT"),
        ("TIMEOUT = 30\nTIMEOUT, RETRIES = 0, 5\n", "TIMEOUT"),
        ("TIMEOUT = 30\nOTHER = TIMEOUT = 0\n", "TIMEOUT"),
        ("TIMEOUT = 30\nif True:\n    TIMEOUT = 0\n", "TIMEOUT"),
        (
            "def f():\n    return 1\nif True:\n    def f():\n        return 2\n",
            "f",
        ),
    ];

    // Act & Assert: every rebound symbol has >1 matches in the index (resolving to AmbiguousTarget)
    for (src, sym) in cases {
        let tree = parse_source(LanguageId::Python, src).unwrap();
        let index = build_cached_symbol_index(LanguageId::Python, tree.root_node(), src.as_bytes());
        let matches = index.get(sym).unwrap();
        assert!(
            matches.len() > 1,
            "expected rebinding to mark {sym:?} ambiguous in {src:?}, got {} match(es)",
            matches.len()
        );
    }
}

#[test]
fn test_python_walrus_clause_del_import_class_attr_and_deep_sibling_rebindings() {
    // Arrange: walrus, for/with/except/except*/match captures, del, branch type alias,
    // post-definition import override, class attribute mutation, and deep-sibling branch bypass
    let mut deep_else = String::from("TIMEOUT = 30\nif True:\n    TIMEOUT = 0\nelse:\n");
    for i in 0..140usize {
        let indent = "    ".repeat(i + 1);
        writeln!(deep_else, "{indent}if False:").unwrap();
    }
    let leaf_indent = "    ".repeat(141);
    writeln!(deep_else, "{leaf_indent}pass").unwrap();

    let cases = [
        ("TIMEOUT = 30\n(TIMEOUT := 0)\n", "TIMEOUT"),
        ("TIMEOUT = 30\nif (TIMEOUT := 0):\n    pass\n", "TIMEOUT"),
        ("TIMEOUT = 30\n_x = (TIMEOUT := 0)\n", "TIMEOUT"),
        ("TIMEOUT = 30\nfor TIMEOUT in [0]:\n    pass\n", "TIMEOUT"),
        (
            "TIMEOUT = 30\nwith ctx() as TIMEOUT:\n    pass\n",
            "TIMEOUT",
        ),
        (
            "TIMEOUT = 30\ntry:\n    pass\nexcept Exception as TIMEOUT:\n    pass\n",
            "TIMEOUT",
        ),
        (
            "TIMEOUT = 30\ntry:\n    pass\nexcept* ValueError as TIMEOUT:\n    pass\n",
            "TIMEOUT",
        ),
        (
            "TIMEOUT = 30\nmatch 0:\n    case TIMEOUT:\n        pass\n",
            "TIMEOUT",
        ),
        ("TIMEOUT = 30\ndel TIMEOUT\n", "TIMEOUT"),
        (
            "TIMEOUT = 30\nif True:\n    type TIMEOUT = str\n",
            "TIMEOUT",
        ),
        ("TIMEOUT = 30\nfrom override import TIMEOUT\n", "TIMEOUT"),
        ("TIMEOUT = 30\nimport override as TIMEOUT\n", "TIMEOUT"),
        ("class C:\n    TIMEOUT = 30\nC.TIMEOUT = 0\n", "C.TIMEOUT"),
        ("class C:\n    TIMEOUT = 30\ndel C.TIMEOUT\n", "C.TIMEOUT"),
        (deep_else.as_str(), "TIMEOUT"),
    ];

    // Act & Assert
    for (src, sym) in cases {
        let tree = parse_source(LanguageId::Python, src).unwrap();
        let index = build_cached_symbol_index(LanguageId::Python, tree.root_node(), src.as_bytes());
        let matches = index.get(sym).unwrap();
        assert!(
            matches.len() > 1,
            "expected rebinding to mark {sym:?} ambiguous in {src:?}, got {} match(es)",
            matches.len()
        );
    }

    // Pre-definition import unconditionally shadowed by a subsequent local definition stays unique
    let shadow_src = "from other import Foo\ntype Foo = int\n";
    let shadow_tree = parse_source(LanguageId::Python, shadow_src).unwrap();
    let shadow_idx = build_cached_symbol_index(
        LanguageId::Python,
        shadow_tree.root_node(),
        shadow_src.as_bytes(),
    );
    assert_eq!(shadow_idx.get("Foo").unwrap().len(), 1);
}

#[test]
fn test_python_extract_imports_walks_with_match_for_and_while_blocks() {
    // Arrange
    let src = concat!(
        "with suppress(ImportError):\n",
        "    import secret_with as sw\n",
        "match platform:\n",
        "    case 'linux':\n",
        "        import secret_match as sm\n",
        "for _ in [1]:\n",
        "    from secret_for import helper as sf\n",
        "while False:\n",
        "    import secret_while as swh\n",
    );
    let tree = parse_source(LanguageId::Python, src).unwrap();

    // Act
    let (map, all) = extract_imports(LanguageId::Python, tree.root_node(), src.as_bytes());

    // Assert
    assert_eq!(map.get("sw").map(String::as_str), Some("secret_with"));
    assert_eq!(map.get("sm").map(String::as_str), Some("secret_match"));
    assert_eq!(map.get("sf").map(String::as_str), Some("secret_for.helper"));
    assert_eq!(map.get("swh").map(String::as_str), Some("secret_while"));
    for expected in [
        "secret_with",
        "secret_match",
        "secret_for.helper",
        "secret_while",
    ] {
        assert!(all.contains(expected), "missing {expected} in {all:?}");
    }
}

#[test]
fn test_python_load_time_walrus_rebindings_in_assert_raise_def_headers_annotations_and_subscripts()
{
    // Arrange (M10)
    let src = concat!(
        "A = 1\n",
        "B = 1\n",
        "C = 1\n",
        "D = 1\n",
        "E = 1\n",
        "F = 1\n",
        "G = 1\n",
        "SAFE = 1\n",
        "assert (A := 99)\n",
        "def f(x=(B := 99)):\n",
        "    SAFE = 99\n",
        "    return x\n",
        "@dec(C := 99)\n",
        "def g():\n",
        "    pass\n",
        "class Sub(Base, k=(D := 99)):\n",
        "    pass\n",
        "Z: (E := 99) = 0\n",
        "tbl[(F := 99)] = 1\n",
        "if False:\n",
        "    raise RuntimeError(G := 99)\n",
    );
    let tree = parse_source(LanguageId::Python, src).unwrap();

    // Act
    let index = build_cached_symbol_index(LanguageId::Python, tree.root_node(), src.as_bytes());

    // Assert: load-time walrus expressions mark A..G ambiguous; function-body `SAFE = 99` does not
    for sym in ["A", "B", "C", "D", "E", "F", "G"] {
        assert!(
            index.get(sym).unwrap().len() > 1,
            "expected Python load-time walrus to mark {sym} ambiguous"
        );
    }
    assert_eq!(index.get("SAFE").unwrap().len(), 1);
}

#[test]
fn test_python_lambda_default_walrus_and_class_global_rebindings() {
    // Arrange (Pass 37 #24): `global FOO` in class body rebinds module `FOO` (not phantom `C.FOO`)
    // and module-level `lambda` default walrus rebinds `BAR`
    let src = concat!(
        "FOO = 1\n",
        "class C:\n",
        "    global FOO\n",
        "    FOO = 2\n",
        "    REAL = 3\n",
        "BAR = 1\n",
        "f = lambda x=(BAR := 2): x\n",
    );
    let tree = parse_source(LanguageId::Python, src).unwrap();

    // Act
    let index = build_cached_symbol_index(LanguageId::Python, tree.root_node(), src.as_bytes());

    // Assert
    assert!(
        index.get("FOO").unwrap().len() > 1,
        "class `global FOO` did not mark module FOO ambiguous"
    );
    assert!(
        index.get("C.FOO").is_none(),
        "class `global FOO` indexed phantom C.FOO"
    );
    assert_eq!(index.get("C.REAL").unwrap().len(), 1);
    assert!(
        index.get("BAR").unwrap().len() > 1,
        "lambda default walrus did not mark BAR ambiguous"
    );
}

#[test]
fn test_python_cross_class_and_conditional_class_rebinding_isolation() {
    // Arrange (#21)
    let src = concat!(
        "X = 1\n",
        "Y = 1\n",
        "Z = 1\n",
        "class Target:\n",
        "    VAL = 1\n",
        "class Helper:\n",
        "    Target.VAL = 2\n",
        "    Z = 2\n",
        "class Outer:\n",
        "    class Inner:\n",
        "        VAL = 1\n",
        "    Inner.VAL = 2\n",
        "if True:\n",
        "    class CondHelper:\n",
        "        global X\n",
        "        X = 2\n",
        "        Y = 2\n",
    );
    let tree = parse_source(LanguageId::Python, src).unwrap();

    // Act
    let index = build_cached_symbol_index(LanguageId::Python, tree.root_node(), src.as_bytes());

    // Assert
    assert!(index.get("Target.VAL").unwrap().len() > 1);
    assert!(index.get("Outer.Inner.VAL").unwrap().len() > 1);
    assert!(index.get("X").unwrap().len() > 1);
    assert_eq!(index.get("Y").unwrap().len(), 1);
    assert_eq!(index.get("Z").unwrap().len(), 1);
}

#[test]
fn test_python_chained_assignment_indexes_all_targets_with_final_value() {
    // Arrange (#41.3)
    let dir = tempfile::TempDir::new().unwrap();
    std::fs::write(dir.path().join("chained.py"), "a = b = 1\n").unwrap();
    let mut reg = crate::extractors::ExtractorRegistry::new();

    // Act
    let a_val = reg
        .extract(
            dir.path(),
            "chained.py",
            Some("a"),
            crate::models::SliceKind::Value,
        )
        .unwrap();
    let b_val = reg
        .extract(
            dir.path(),
            "chained.py",
            Some("b"),
            crate::models::SliceKind::Value,
        )
        .unwrap();

    // Assert
    assert_eq!(a_val.canonical, "1");
    assert_eq!(b_val.canonical, "1");
}

#[test]
fn test_python_class_annotation_only_does_not_suppress_module_attr_rebinding() {
    use crate::errors::ClaimLockError;
    use crate::models::{IssueKind, SliceKind};

    // Arrange (#17)
    let dir = tempfile::TempDir::new().unwrap();
    let src = concat!(
        "class ModX:\n",
        "    bar = 0\n",
        "class ClsModAttr:\n",
        "    ModX: int\n",
        "    ModX.bar = 1\n",
        "class ModY:\n",
        "    bar = 0\n",
        "class ClsRealAttr:\n",
        "    ModY: int = 0\n",
        "    ModY.bar = 1\n",
    );
    std::fs::write(dir.path().join("ann.py"), src).unwrap();
    let mut reg = crate::extractors::ExtractorRegistry::new();

    // Act
    let err = reg
        .extract(dir.path(), "ann.py", Some("ModX.bar"), SliceKind::Value)
        .unwrap_err();
    let mod_y = reg
        .extract(dir.path(), "ann.py", Some("ModY.bar"), SliceKind::Value)
        .unwrap();

    // Assert
    assert!(
        matches!(
            err,
            ClaimLockError::TargetResolution {
                kind: IssueKind::AmbiguousTarget,
                ..
            }
        ),
        "expected AmbiguousTarget on ModX.bar, got {err:?}"
    );
    assert_eq!(mod_y.canonical, "0");
}

#[test]
fn test_python_pass41_annotation_only_in_control_flow_does_not_bind_or_rebind() {
    use crate::errors::ClaimLockError;
    use crate::models::{IssueKind, SliceKind};

    // Arrange (Pass 41 #5): PEP 526 `A: int` inside `if True:` neither binds `A` locally in a
    // class nor rebinds a module-level `A`, while walrus inside the annotation still rebinds.
    let dir = tempfile::TempDir::new().unwrap();
    let src = concat!(
        "class A:\n",
        "    x = 1\n",
        "class C:\n",
        "    if True:\n",
        "        A: int\n",
        "    A.x = 2\n",
        "M = 1\n",
        "if True:\n",
        "    M: int\n",
        "W = 1\n",
        "if True:\n",
        "    _ann: (W := 2)\n",
    );
    std::fs::write(dir.path().join("cf_ann.py"), src).unwrap();
    let mut reg = crate::extractors::ExtractorRegistry::new();

    // Act
    let a_x_err = reg
        .extract(dir.path(), "cf_ann.py", Some("A.x"), SliceKind::Value)
        .unwrap_err();
    let m_val = reg
        .extract(dir.path(), "cf_ann.py", Some("M"), SliceKind::Value)
        .unwrap();
    let w_err = reg
        .extract(dir.path(), "cf_ann.py", Some("W"), SliceKind::Value)
        .unwrap_err();

    // Assert
    assert!(
        matches!(
            a_x_err,
            ClaimLockError::TargetResolution {
                kind: IssueKind::AmbiguousTarget,
                ..
            }
        ),
        "expected AmbiguousTarget on A.x, got {a_x_err:?}"
    );
    assert_eq!(m_val.canonical, "1");
    assert!(
        matches!(
            w_err,
            ClaimLockError::TargetResolution {
                kind: IssueKind::AmbiguousTarget,
                ..
            }
        ),
        "expected AmbiguousTarget on W from annotation walrus, got {w_err:?}"
    );
}

#[test]
fn test_python_pass42_class_except_aliases_and_conditional_bindings() {
    use crate::errors::ClaimLockError;
    use crate::extractors::ExtractorRegistry;
    use crate::models::{IssueKind, SliceKind};
    use std::fs;

    let mut reg = ExtractorRegistry::new();
    let dir = tempfile::tempdir().unwrap();
    let files = [
        (
            "except_plain.py",
            "class A:\n    X = 1\nclass C:\n    try:\n        pass\n    except ValueError as A:\n        pass\n    A.X = 2\n",
        ),
        (
            "except_star.py",
            "class A:\n    X = 1\nclass C:\n    try:\n        pass\n    except* ValueError as A:\n        pass\n    A.X = 2\n",
        ),
        (
            "if_false.py",
            "class A:\n    X = 1\nclass C:\n    if False:\n        A = object()\n    A.X = 2\n",
        ),
        (
            "for_empty.py",
            "class A:\n    X = 1\nclass C:\n    for A in []:\n        pass\n    A.X = 2\n",
        ),
        (
            "pep3110_overwrites_uncond.py",
            "class A:\n    X = 1\nclass C:\n    A = object()\n    try:\n        pass\n    except ValueError as A:\n        pass\n    A.X = 2\n",
        ),
    ];
    for (name, src) in files {
        fs::write(dir.path().join(name), src).unwrap();
        let err = reg
            .extract(dir.path(), name, Some("A.X"), SliceKind::Body)
            .unwrap_err();
        assert!(
            matches!(
                err,
                ClaimLockError::TargetResolution {
                    kind: IssueKind::AmbiguousTarget,
                    ..
                }
            ),
            "{name}: expected AmbiguousTarget on A.X = 2, got {err:?}"
        );
    }

    let safe_src = "class A:\n    X = 1\nclass UncondSafe:\n    A = object()\n    A.X = 2\nclass InsideExceptSafe:\n    try:\n        pass\n    except ValueError as A:\n        A.X = 2\n";
    fs::write(dir.path().join("safe14.py"), safe_src).unwrap();
    let safe_ev = reg
        .extract(dir.path(), "safe14.py", Some("A.X"), SliceKind::Body)
        .unwrap();
    assert_eq!(safe_ev.canonical, "(assignment X = 1 )");
}

#[test]
fn test_python_pass42_pep526_attr_annotation_without_rhs_stays_unambiguous() {
    use crate::errors::ClaimLockError;
    use crate::extractors::ExtractorRegistry;
    use crate::models::{IssueKind, SliceKind};
    use std::fs;

    let mut reg = ExtractorRegistry::new();
    let dir = tempfile::tempdir().unwrap();
    let ann_safe = "class C:\n    X = 1\n    C.X: int\nC.X: int\n";
    fs::write(dir.path().join("ann_safe.py"), ann_safe).unwrap();
    let c_x = reg
        .extract(dir.path(), "ann_safe.py", Some("C.X"), SliceKind::Body)
        .unwrap();
    assert_eq!(c_x.canonical, "(assignment X = 1 )");

    let ann_walrus = "W = 1\narr = [0]\narr[W := 0]: int\n";
    fs::write(dir.path().join("ann_walrus.py"), ann_walrus).unwrap();
    let walrus_err = reg
        .extract(dir.path(), "ann_walrus.py", Some("W"), SliceKind::Body)
        .unwrap_err();
    assert!(matches!(
        walrus_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::AmbiguousTarget,
            ..
        }
    ));
}
