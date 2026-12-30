use std::fs;
use std::time::{Duration, Instant};

use tempfile::TempDir;

use crate::errors::ClaimLockError;
use crate::extractors::languages::{LanguageId, parse_source};
use crate::extractors::treesitter::tests::{TreeSitterExtractor, extract_ok};
use crate::extractors::treesitter::{ParsedSource, extract_from_tree_cached};
use crate::models::{IssueKind, SliceKind};

#[test]
fn test_python_body_formatter_invariance_docstrings_comments_quotes_trailing_commas() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let f1 = dir.path().join("f1.py");
    let f2 = dir.path().join("f2.py");
    fs::write(
        &f1,
        "def greet(name: str) -> str:\n    \"\"\"Doc 1.\"\"\"\n    # comment\n    return f(name, 'hi',)\n",
    )
    .unwrap();
    fs::write(
        &f2,
        "def greet(\n    name: str,\n) -> str:\n    \"\"\"Doc 2 changed.\"\"\"\n    return f(name, \"hi\")\n",
    )
    .unwrap();
    let ext = TreeSitterExtractor;

    // Act
    let b1 = ext
        .extract(&f1, "f1.py", Some("greet"), SliceKind::Body)
        .unwrap();
    let b2 = ext
        .extract(&f2, "f2.py", Some("greet"), SliceKind::Body)
        .unwrap();

    // Assert
    assert_eq!(b1.sig, b2.sig);
}

#[test]
fn test_string_literal_whitespace_is_preserved_across_languages() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let rs_a = dir.path().join("a.rs");
    let rs_b = dir.path().join("b.rs");
    let go_a = dir.path().join("a.go");
    let go_b = dir.path().join("b.go");
    let java_a = dir.path().join("A.java");
    let java_b = dir.path().join("B.java");
    let ts_a = dir.path().join("a.ts");
    let ts_b = dir.path().join("b.ts");
    let py_a = dir.path().join("a.py");
    let py_b = dir.path().join("b.py");

    fs::write(
        &rs_a,
        "pub const S: &str = \" \";\npub const R: &str = r#\" \"#;\n",
    )
    .unwrap();
    fs::write(
        &rs_b,
        "pub const S: &str = \"\";\npub const R: &str = r#\"\"#;\n",
    )
    .unwrap();
    fs::write(&go_a, "package p\nconst S = \" \"\nconst R = ` `\n").unwrap();
    fs::write(&go_b, "package p\nconst S = \"\"\nconst R = ``\n").unwrap();
    fs::write(&java_a, "class A { static final String S = \" \"; }\n").unwrap();
    fs::write(&java_b, "class B { static final String S = \"\"; }\n").unwrap();
    fs::write(&ts_a, "export const T = ` `;\n").unwrap();
    fs::write(&ts_b, "export const T = ``;\n").unwrap();
    fs::write(&py_a, "R = r\" \"\nF = f\" \"\n").unwrap();
    fs::write(&py_b, "R = r\"\"\nF = f\"\"\n").unwrap();

    // Act & Assert
    assert_ne!(
        extract_ok(&rs_a, "a.rs", Some("S"), SliceKind::Value).sig,
        extract_ok(&rs_b, "b.rs", Some("S"), SliceKind::Value).sig
    );
    assert_ne!(
        extract_ok(&rs_a, "a.rs", Some("R"), SliceKind::Value).sig,
        extract_ok(&rs_b, "b.rs", Some("R"), SliceKind::Value).sig
    );
    assert_ne!(
        extract_ok(&go_a, "a.go", Some("S"), SliceKind::Value).sig,
        extract_ok(&go_b, "b.go", Some("S"), SliceKind::Value).sig
    );
    assert_ne!(
        extract_ok(&go_a, "a.go", Some("R"), SliceKind::Value).sig,
        extract_ok(&go_b, "b.go", Some("R"), SliceKind::Value).sig
    );
    assert_ne!(
        extract_ok(&java_a, "A.java", Some("A.S"), SliceKind::Value).sig,
        extract_ok(&java_b, "B.java", Some("B.S"), SliceKind::Value).sig
    );
    assert_ne!(
        extract_ok(&ts_a, "a.ts", Some("T"), SliceKind::Value).sig,
        extract_ok(&ts_b, "b.ts", Some("T"), SliceKind::Value).sig
    );
    assert_ne!(
        extract_ok(&py_a, "a.py", Some("R"), SliceKind::Value).sig,
        extract_ok(&py_b, "b.py", Some("R"), SliceKind::Value).sig
    );
    assert_ne!(
        extract_ok(&py_a, "a.py", Some("F"), SliceKind::Value).sig,
        extract_ok(&py_b, "b.py", Some("F"), SliceKind::Value).sig
    );
}

#[test]
fn test_python_prefixed_and_triple_strings_with_escapes_preserve_text() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let py_a = dir.path().join("a.py");
    let py_b = dir.path().join("b.py");
    fs::write(
        &py_a,
        concat!(
            "F = f\"alpha\\n{user}\"\n",
            "B = b\"hello\\x00world\"\n",
            "T = \"\"\"line one\\nline two\"\"\"\n",
        ),
    )
    .unwrap();
    fs::write(
        &py_b,
        concat!(
            "F = f\"beta\\n{user}\"\n",
            "B = b\"goodbye\\x00world\"\n",
            "T = \"\"\"line one\\nline THREE\"\"\"\n",
        ),
    )
    .unwrap();

    // Act & Assert
    assert_ne!(
        extract_ok(&py_a, "a.py", Some("F"), SliceKind::Value).sig,
        extract_ok(&py_b, "b.py", Some("F"), SliceKind::Value).sig
    );
    assert_ne!(
        extract_ok(&py_a, "a.py", Some("B"), SliceKind::Value).sig,
        extract_ok(&py_b, "b.py", Some("B"), SliceKind::Value).sig
    );
    assert_ne!(
        extract_ok(&py_a, "a.py", Some("T"), SliceKind::Value).sig,
        extract_ok(&py_b, "b.py", Some("T"), SliceKind::Value).sig
    );
}

#[test]
fn test_deeply_nested_ast_returns_broken_instead_of_stack_overflow() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let deep_py = dir.path().join("deep.py");
    let expr = format!("{}1{}", "(".repeat(300), ")".repeat(300));
    fs::write(&deep_py, format!("X = {expr}\n")).unwrap();

    // Act
    let res = TreeSitterExtractor.extract(&deep_py, "deep.py", Some("X"), SliceKind::Value);

    // Assert
    assert!(matches!(
        res,
        Err(ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ..
        })
    ));
}

#[test]
fn test_js_sparse_array_elision_comma_is_preserved_not_treated_as_trailing() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let sparse = dir.path().join("sparse.js");
    let empty = dir.path().join("empty.js");
    let trailing = dir.path().join("trailing.js");
    let normal = dir.path().join("normal.js");
    fs::write(&sparse, "const A = [,];\n").unwrap();
    fs::write(&empty, "const A = [];\n").unwrap();
    fs::write(&trailing, "const A = [1, 2,];\n").unwrap();
    fs::write(&normal, "const A = [1, 2];\n").unwrap();

    // Act
    let r_sparse = extract_ok(&sparse, "sparse.js", Some("A"), SliceKind::Value);
    let r_empty = extract_ok(&empty, "empty.js", Some("A"), SliceKind::Value);
    let r_trailing = extract_ok(&trailing, "trailing.js", Some("A"), SliceKind::Value);
    let r_normal = extract_ok(&normal, "normal.js", Some("A"), SliceKind::Value);

    // Assert
    assert_ne!(r_sparse.sig, r_empty.sig);
    assert_eq!(r_trailing.sig, r_normal.sig);
}

#[test]
fn test_go_signature_canonicalizes_qualified_type_import_aliases() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let f_alias1 = dir.path().join("alias1.go");
    let f_alias2 = dir.path().join("alias2.go");
    let f_default = dir.path().join("default.go");
    let f_v3 = dir.path().join("v3.go");
    fs::write(
        &f_alias1,
        concat!(
            "package client\n",
            "import ghAPI \"github.com/cli/go-gh/v2/pkg/api\"\n",
            "type HTTPError struct {\n    *ghAPI.HTTPError\n}\n",
            "func Wrap(e *ghAPI.HTTPError) (*ghAPI.HTTPError, error) { return e, nil }\n",
        ),
    )
    .unwrap();
    fs::write(
        &f_alias2,
        concat!(
            "package client\n",
            "import goGhAPI \"github.com/cli/go-gh/v2/pkg/api\"\n",
            "type HTTPError struct {\n    *goGhAPI.HTTPError\n}\n",
            "func Wrap(e *goGhAPI.HTTPError) (*goGhAPI.HTTPError, error) { return nil, nil }\n",
        ),
    )
    .unwrap();
    fs::write(
        &f_default,
        concat!(
            "package client\n",
            "import \"github.com/cli/go-gh/v2/pkg/api\"\n",
            "type HTTPError struct {\n    *api.HTTPError\n}\n",
            "func Wrap(e *api.HTTPError) (*api.HTTPError, error) { return e, nil }\n",
        ),
    )
    .unwrap();
    fs::write(
        &f_v3,
        concat!(
            "package client\n",
            "import ghAPI \"github.com/cli/go-gh/v3/pkg/api\"\n",
            "type HTTPError struct {\n    *ghAPI.HTTPError\n}\n",
            "func Wrap(e *ghAPI.HTTPError) (*ghAPI.HTTPError, error) { return e, nil }\n",
        ),
    )
    .unwrap();

    // Act
    let st1 = extract_ok(
        &f_alias1,
        "alias1.go",
        Some("HTTPError"),
        SliceKind::Signature,
    );
    let st2 = extract_ok(
        &f_alias2,
        "alias2.go",
        Some("HTTPError"),
        SliceKind::Signature,
    );
    let st_def = extract_ok(
        &f_default,
        "default.go",
        Some("HTTPError"),
        SliceKind::Signature,
    );
    let st_v3 = extract_ok(&f_v3, "v3.go", Some("HTTPError"), SliceKind::Signature);
    let wrap_1 = extract_ok(&f_alias1, "alias1.go", Some("Wrap"), SliceKind::Signature);
    let wrap_2 = extract_ok(&f_alias2, "alias2.go", Some("Wrap"), SliceKind::Signature);
    let wrap_v3 = extract_ok(&f_v3, "v3.go", Some("Wrap"), SliceKind::Signature);

    // Assert
    assert_eq!(st1.sig, st2.sig);
    assert_eq!(st1.sig, st_def.sig);
    assert_ne!(st1.sig, st_v3.sig);
    assert_eq!(wrap_1.sig, wrap_2.sig);
    assert_ne!(wrap_1.sig, wrap_v3.sig);
}

#[test]
fn test_java_signature_strips_field_initializers_and_canonicalizes_annotations() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let f1 = dir.path().join("Holder1.java");
    let f2 = dir.path().join("Holder2.java");
    let f3 = dir.path().join("Holder3.java");
    fs::write(
        &f1,
        concat!(
            "public class Holder {\n",
            "    public final ThreadLocal<String> tl = new ThreadLocal<>();\n",
            "    public int a = 1, b = 2;\n",
            "    @Deprecated\n",
            "    @CanIgnoreReturnValue\n",
            "    @SuppressWarnings(\"unchecked\")\n",
            "    public String build() { return \"a\"; }\n",
            "}\n",
        ),
    )
    .unwrap();
    fs::write(
        &f2,
        concat!(
            "public class Holder {\n",
            "    public final ThreadLocal<String> tl = null;\n",
            "    public int a, b;\n",
            "    @SuppressWarnings(\"unchecked\")\n",
            "    @CanIgnoreReturnValue\n",
            "    @Deprecated\n",
            "    public String build() { return \"b\"; }\n",
            "}\n",
        ),
    )
    .unwrap();
    fs::write(
        &f3,
        concat!(
            "public class Holder {\n",
            "    public final ThreadLocal<String> tl;\n",
            "    @SuppressWarnings(\"rawtypes\")\n",
            "    @Deprecated\n",
            "    @CanIgnoreReturnValue\n",
            "    public String build() { return \"c\"; }\n",
            "}\n",
        ),
    )
    .unwrap();

    // Act
    let tl_sig1 = extract_ok(&f1, "Holder1.java", Some("Holder.tl"), SliceKind::Signature);
    let tl_sig2 = extract_ok(&f2, "Holder2.java", Some("Holder.tl"), SliceKind::Signature);
    let tl_sig3 = extract_ok(&f3, "Holder3.java", Some("Holder.tl"), SliceKind::Signature);
    let tl_val1 = extract_ok(&f1, "Holder1.java", Some("Holder.tl"), SliceKind::Value);
    let tl_val2 = extract_ok(&f2, "Holder2.java", Some("Holder.tl"), SliceKind::Value);
    let multi_sig = extract_ok(&f1, "Holder1.java", Some("Holder.a"), SliceKind::Signature);
    let build1 = extract_ok(
        &f1,
        "Holder1.java",
        Some("Holder.build"),
        SliceKind::Signature,
    );
    let build2 = extract_ok(
        &f2,
        "Holder2.java",
        Some("Holder.build"),
        SliceKind::Signature,
    );
    let build3 = extract_ok(
        &f3,
        "Holder3.java",
        Some("Holder.build"),
        SliceKind::Signature,
    );

    // Assert
    assert_eq!(tl_sig1.sig, tl_sig2.sig);
    assert_eq!(tl_sig1.sig, tl_sig3.sig);
    assert_eq!(
        tl_sig1.snapshot.as_deref(),
        Some("public final ThreadLocal<String> tl;")
    );
    assert_ne!(tl_val1.sig, tl_val2.sig);
    assert_eq!(multi_sig.snapshot.as_deref(), Some("public int a, b;"));
    assert_eq!(build1.sig, build2.sig);
    assert_ne!(build1.sig, build3.sig);
}

#[test]
fn test_java_signature_excludes_private_members_in_enclosing_types_only() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let f1 = dir.path().join("Api1.java");
    let f2 = dir.path().join("Api2.java");
    fs::write(
        &f1,
        concat!(
            "public class Api {\n",
            "    private int secret = 42;\n",
            "    private Api(int internal) {}\n",
            "    private void privateHelper() {}\n",
            "    @SuppressWarnings(\"private-api\")\n",
            "    public void open() {}\n",
            "    public final String version = \"v1\";\n",
            "}\n",
            "public enum Mode {\n",
            "    FAST;\n",
            "    private int weight = 1;\n",
            "    private void tune() {}\n",
            "    public int id() { return weight; }\n",
            "}\n",
            "public record Money(int cents) {\n",
            "    private static final int ZERO = 0;\n",
            "    private boolean isZero() { return cents == ZERO; }\n",
            "    public boolean isPositive() { return cents > ZERO; }\n",
            "}\n",
        ),
    )
    .unwrap();
    fs::write(
        &f2,
        concat!(
            "public class Api {\n",
            "    private long renamedSecret = 99;\n",
            "    private void brandNewPrivateHelper(String s) {}\n",
            "    @SuppressWarnings(\"private-api\")\n",
            "    public void open() { brandNewPrivateHelper(\"x\"); }\n",
            "    public final String version = \"v2\";\n",
            "}\n",
            "public enum Mode {\n",
            "    FAST;\n",
            "    public int id() { return 1; }\n",
            "}\n",
            "public record Money(int cents) {\n",
            "    public boolean isPositive() { return cents > 0; }\n",
            "}\n",
        ),
    )
    .unwrap();

    // Act
    let cls1 = extract_ok(&f1, "Api1.java", Some("Api"), SliceKind::Signature);
    let cls2 = extract_ok(&f2, "Api2.java", Some("Api"), SliceKind::Signature);
    let enum1 = extract_ok(&f1, "Api1.java", Some("Mode"), SliceKind::Signature);
    let enum2 = extract_ok(&f2, "Api2.java", Some("Mode"), SliceKind::Signature);
    let rec1 = extract_ok(&f1, "Api1.java", Some("Money"), SliceKind::Signature);
    let rec2 = extract_ok(&f2, "Api2.java", Some("Money"), SliceKind::Signature);
    let direct_m = extract_ok(
        &f1,
        "Api1.java",
        Some("Api.privateHelper"),
        SliceKind::Signature,
    );
    let direct_f = extract_ok(&f1, "Api1.java", Some("Api.secret"), SliceKind::Signature);

    // Assert
    assert_eq!(cls1.sig, cls2.sig);
    let cls_snap = cls1.snapshot.as_deref().unwrap();
    assert!(!cls_snap.contains("secret"));
    assert!(!cls_snap.contains("privateHelper"));
    assert!(!cls_snap.contains("internal"));
    assert!(cls_snap.contains("public void open()"));
    assert!(cls_snap.contains("public final String version;"));
    assert_eq!(enum1.sig, enum2.sig);
    assert_eq!(rec1.sig, rec2.sig);
    assert_eq!(
        direct_m.snapshot.as_deref(),
        Some("private void privateHelper()")
    );
    assert_eq!(direct_f.snapshot.as_deref(), Some("private int secret;"));
}

#[test]
fn test_java_signature_excludes_private_nested_types_initializers_and_sorts_annotated_types() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let f1 = dir.path().join("Box1.java");
    let f2 = dir.path().join("Box2.java");
    fs::write(
        &f1,
        concat!(
            "public class Box {\n",
            "    static { System.out.println(\"init1\"); }\n",
            "    { int localInit = 1; }\n",
            "    private static class Hidden { int a; }\n",
            "    private enum Secret { X }\n",
            "    private record Pair(int x) {}\n",
            "    public @A @B String value() { return \"x\"; }\n",
            "}\n",
        ),
    )
    .unwrap();
    fs::write(
        &f2,
        concat!(
            "public class Box {\n",
            "    static { System.out.println(\"init2\"); }\n",
            "    public @B @A String value() { return \"y\"; }\n",
            "}\n",
        ),
    )
    .unwrap();

    // Act
    let s1 = extract_ok(&f1, "Box1.java", Some("Box"), SliceKind::Signature);
    let s2 = extract_ok(&f2, "Box2.java", Some("Box"), SliceKind::Signature);

    // Assert
    assert_eq!(s1.sig, s2.sig);
    let snap = s1.snapshot.as_deref().unwrap();
    assert!(!snap.contains("Hidden"));
    assert!(!snap.contains("Secret"));
    assert!(!snap.contains("Pair"));
    assert!(!snap.contains("init1"));
    assert!(!snap.contains("localInit"));
    assert!(snap.contains("String value()"));
}

#[test]
fn test_python_tuple_trailing_comma_semantics_single_vs_multi_element() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let f_single = dir.path().join("single.py");
    let f_single_comment = dir.path().join("single_comment.py");
    let f_paren = dir.path().join("paren.py");
    let f_multi_trailing = dir.path().join("multi_trailing.py");
    let f_multi_plain = dir.path().join("multi_plain.py");
    fs::write(&f_single, "X = (1,)\n").unwrap();
    fs::write(&f_single_comment, "X = (1, # preserve comma\n)\n").unwrap();
    fs::write(&f_paren, "X = (1)\n").unwrap();
    fs::write(&f_multi_trailing, "X = (1, 2,)\n").unwrap();
    fs::write(&f_multi_plain, "X = (1, 2)\n").unwrap();

    // Act
    let single = extract_ok(&f_single, "single.py", Some("X"), SliceKind::Value);
    let single_comment = extract_ok(
        &f_single_comment,
        "single_comment.py",
        Some("X"),
        SliceKind::Value,
    );
    let paren = extract_ok(&f_paren, "paren.py", Some("X"), SliceKind::Value);
    let multi_trailing = extract_ok(
        &f_multi_trailing,
        "multi_trailing.py",
        Some("X"),
        SliceKind::Value,
    );
    let multi_plain = extract_ok(
        &f_multi_plain,
        "multi_plain.py",
        Some("X"),
        SliceKind::Value,
    );

    // Assert
    assert_ne!(single.sig, paren.sig);
    assert_ne!(single.canonical, paren.canonical);
    assert_eq!(single.canonical, "(tuple ( 1 , ) )");
    assert_eq!(single.sig, single_comment.sig);
    assert_eq!(single.canonical, single_comment.canonical);
    assert_eq!(multi_trailing.sig, multi_plain.sig);
    assert_eq!(multi_trailing.canonical, "(tuple ( 1 , 2 ) )");
}

#[test]
fn test_python_large_tuple_normalizes_in_linear_time() {
    // Arrange: 20,000-element Python tuples with and without a trailing comma.
    let elems = vec!["1"; 20_000].join(",");
    let src_plain = format!("X = ({elems})\n");
    let src_trailing = format!("X = ({elems},)\n");
    let tree_plain = parse_source(LanguageId::Python, &src_plain).unwrap();
    let tree_trailing = parse_source(LanguageId::Python, &src_trailing).unwrap();
    let parsed_plain = ParsedSource::new(LanguageId::Python, src_plain, tree_plain);
    let parsed_trailing = ParsedSource::new(LanguageId::Python, src_trailing, tree_trailing);

    // Act: time CST normalization itself (separate from tree-sitter C parsing).
    let start_plain = Instant::now();
    let plain =
        extract_from_tree_cached(&parsed_plain, Some("X"), SliceKind::Value, "large.py#X").unwrap();
    let elapsed_plain = start_plain.elapsed();

    let start_trailing = Instant::now();
    let trailing = extract_from_tree_cached(
        &parsed_trailing,
        Some("X"),
        SliceKind::Value,
        "large_trailing.py#X",
    )
    .unwrap();
    let elapsed_trailing = start_trailing.elapsed();

    // Assert
    assert_eq!(plain.sig, trailing.sig);
    assert_eq!(plain.canonical, trailing.canonical);
    assert!(
        elapsed_plain < Duration::from_secs(1),
        "20,000-element Python tuple normalization took {elapsed_plain:?} (budget < 1s)"
    );
    assert!(
        elapsed_trailing < Duration::from_secs(1),
        "20,000-element Python trailing-comma tuple normalization took {elapsed_trailing:?} (budget < 1s)"
    );
}

#[test]
fn test_python_docstrings_strip_plain_raw_unicode_and_concatenated_literals_only() {
    // Arrange: valid Python docstring forms across module, class, and function scopes.
    let dir = TempDir::new().unwrap();
    let baseline = dir.path().join("baseline.py");
    fs::write(
        &baseline,
        concat!(
            "class Box:\n",
            "    x = 1\n\n",
            "def work():\n",
            "    return 1\n",
        ),
    )
    .unwrap();

    let base_mod = extract_ok(&baseline, "baseline.py", None, SliceKind::Body);
    let base_cls = extract_ok(&baseline, "baseline.py", Some("Box"), SliceKind::Body);
    let base_fn = extract_ok(&baseline, "baseline.py", Some("work"), SliceKind::Body);

    let valid_docstrings = [
        "\"doc\"",
        "\"\"\"doc\"\"\"",
        "r\"raw\"",
        "u\"uni\"",
        "R\"raw\"",
        "U\"uni\"",
        "\"a\" \"b\"",
        "r\"a\" \"b\"",
        "(\"line 1 \"\n    \"line 2\")",
        "((\"nested\"))",
        "(\n    # comment inside parens\n    r\"raw \"\n    \"plain\"\n)",
    ];

    for (idx, doc) in valid_docstrings.iter().enumerate() {
        let name = format!("valid_{idx}.py");
        let path = dir.path().join(&name);
        fs::write(
            &path,
            format!(
                "{doc}\nclass Box:\n    {doc}\n    x = 1\n\ndef work():\n    {doc}\n    return 1\n"
            ),
        )
        .unwrap();

        // Act
        let mod_body = extract_ok(&path, &name, None, SliceKind::Body);
        let cls_body = extract_ok(&path, &name, Some("Box"), SliceKind::Body);
        let fn_body = extract_ok(&path, &name, Some("work"), SliceKind::Body);

        // Assert
        assert_eq!(
            mod_body.sig, base_mod.sig,
            "module docstring {doc} should be stripped"
        );
        assert_eq!(
            cls_body.sig, base_cls.sig,
            "class docstring {doc} should be stripped"
        );
        assert_eq!(
            fn_body.sig, base_fn.sig,
            "function docstring {doc} should be stripped"
        );
    }
}

#[test]
fn test_python_non_docstring_fstrings_bytes_tstrings_are_not_stripped() {
    // Arrange: runtime/non-docstring string expressions that MUST NOT be stripped.
    let dir = TempDir::new().unwrap();
    let cases = [
        ("f\"{charge_card()}\"", "f\"{refund_card()}\""),
        ("f\"static\"", "f\"changed\""),
        ("F\"upper\"", "F\"UPPER2\""),
        ("fr\"rawf\"", "fr\"rawf2\""),
        ("b\"bytes\"", "b\"other\""),
        ("B\"BYTES\"", "B\"OTHER\""),
        ("rb\"rawb\"", "rb\"rawb2\""),
        ("br\"rawb\"", "br\"rawb2\""),
        ("t\"tmpl\"", "t\"tmpl2\""),
        ("\"doc\" f\"{x()}\"", "\"doc\" f\"{y()}\""),
        ("\"doc\" b\"bytes\"", "\"doc\" b\"other\""),
        ("(\"a\",)", "(\"b\",)"),
        ("(f\"{charge_card()}\")", "(f\"{refund_card()}\")"),
        ("(b\"bytes\")", "(b\"other\")"),
        ("(\"a\"\n    f\"{x()}\")", "(\"a\"\n    f\"{y()}\")"),
        ("(\"a\" + \"b\")", "(\"a\" + \"c\")"),
    ];

    for (idx, (expr_a, expr_b)) in cases.iter().enumerate() {
        let name_a = format!("case_{idx}_a.py");
        let name_b = format!("case_{idx}_b.py");
        let path_a = dir.path().join(&name_a);
        let path_b = dir.path().join(&name_b);
        fs::write(
            &path_a,
            format!(
                "{expr_a}\nclass Box:\n    {expr_a}\n    x = 1\n\ndef work():\n    {expr_a}\n    return 1\n"
            ),
        )
        .unwrap();
        fs::write(
            &path_b,
            format!(
                "{expr_b}\nclass Box:\n    {expr_b}\n    x = 1\n\ndef work():\n    {expr_b}\n    return 1\n"
            ),
        )
        .unwrap();

        // Act
        let mod_a = extract_ok(&path_a, &name_a, None, SliceKind::Body);
        let mod_b = extract_ok(&path_b, &name_b, None, SliceKind::Body);
        let cls_a = extract_ok(&path_a, &name_a, Some("Box"), SliceKind::Body);
        let cls_b = extract_ok(&path_b, &name_b, Some("Box"), SliceKind::Body);
        let fn_a = extract_ok(&path_a, &name_a, Some("work"), SliceKind::Body);
        let fn_b = extract_ok(&path_b, &name_b, Some("work"), SliceKind::Body);

        // Assert
        assert_ne!(
            mod_a.sig, mod_b.sig,
            "module {expr_a} vs {expr_b} must drift"
        );
        assert_ne!(
            cls_a.sig, cls_b.sig,
            "class {expr_a} vs {expr_b} must drift"
        );
        assert_ne!(
            fn_a.sig, fn_b.sig,
            "function {expr_a} vs {expr_b} must drift"
        );
    }
}

#[test]
fn test_python_fstring_format_specifiers_preserve_static_and_dynamic_text() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let static_cases = [
        "def f(x): return f\"{x:.2f}\"\n",
        "def f(x): return f\"{x:x}\"\n",
        "def f(x): return f\"{x:0>5}\"\n",
        "def f(x): return f\"{x: d}\"\n",
        "def f(x): return f\"{x:d}\"\n",
        "def f(x): return f\"{x:}\"\n",
    ];
    let mut static_sigs = Vec::new();
    for (idx, src) in static_cases.iter().enumerate() {
        let name = format!("static_{idx}.py");
        let path = dir.path().join(&name);
        fs::write(&path, src).unwrap();
        static_sigs.push(extract_ok(&path, &name, Some("f"), SliceKind::Body).sig);
    }

    let dyn_a = dir.path().join("dyn_a.py");
    let dyn_a_spaced = dir.path().join("dyn_a_spaced.py");
    let dyn_b = dir.path().join("dyn_b.py");
    let dyn_c = dir.path().join("dyn_c.py");
    fs::write(&dyn_a, "def f(x, w): return f\"{x:0>{w}.2f}\"\n").unwrap();
    fs::write(&dyn_a_spaced, "def f(x, w): return f\"{x:0>{ w }.2f}\"\n").unwrap();
    fs::write(&dyn_b, "def f(x, w): return f\"{x:<{w}x}\"\n").unwrap();
    fs::write(&dyn_c, "def f(x, w): return f\"{x:{w}}\"\n").unwrap();

    // Act
    let sig_dyn_a = extract_ok(&dyn_a, "dyn_a.py", Some("f"), SliceKind::Body).sig;
    let sig_dyn_a_spaced =
        extract_ok(&dyn_a_spaced, "dyn_a_spaced.py", Some("f"), SliceKind::Body).sig;
    let sig_dyn_b = extract_ok(&dyn_b, "dyn_b.py", Some("f"), SliceKind::Body).sig;
    let sig_dyn_c = extract_ok(&dyn_c, "dyn_c.py", Some("f"), SliceKind::Body).sig;

    // Assert: every static format specifier hashes distinctly
    for i in 0..static_sigs.len() {
        for j in (i + 1)..static_sigs.len() {
            assert_ne!(
                static_sigs[i], static_sigs[j],
                "format specifiers {:?} and {:?} must not collide",
                static_cases[i], static_cases[j]
            );
        }
    }
    // Assert: dynamic format specifiers preserve surrounding text while ignoring spaces inside `{ w }`
    assert_eq!(sig_dyn_a, sig_dyn_a_spaced);
    assert_ne!(sig_dyn_a, sig_dyn_b);
    assert_ne!(sig_dyn_a, sig_dyn_c);
    assert_ne!(sig_dyn_b, sig_dyn_c);
}

#[test]
fn test_rust_macro_repetition_separators_are_preserved_with_formatter_invariance() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let write = |name: &str, src: &str| {
        let p = dir.path().join(name);
        fs::write(&p, src).unwrap();
        p
    };
    let pat_comma = write("pat_comma.rs", "macro_rules! m { ($($x:expr),*) => {}; }\n");
    let pat_comma_fmt = write(
        "pat_comma_fmt.rs",
        "macro_rules! m { ($($x:expr) /* c */ , // comma-separated\n *) => {}; }\n",
    );
    let pat_semi = write("pat_semi.rs", "macro_rules! m { ($($x:expr);*) => {}; }\n");
    let pat_none = write("pat_none.rs", "macro_rules! m { ($($x:expr)*) => {}; }\n");

    let rhs_comma = write(
        "rhs_comma.rs",
        "macro_rules! m { ($($x:expr),*) => { vec![$($x),*] }; }\n",
    );
    let rhs_comma_spaced = write(
        "rhs_comma_spaced.rs",
        "macro_rules! m { ($($x:expr) , *) => { vec![$($x) , *] }; }\n",
    );
    let rhs_semi = write(
        "rhs_semi.rs",
        "macro_rules! m { ($($x:expr),*) => { vec![$($x);*] }; }\n",
    );

    // Act
    let ev_pat_comma = extract_ok(&pat_comma, "pat_comma.rs", None, SliceKind::Body);
    let ev_pat_comma_fmt = extract_ok(&pat_comma_fmt, "pat_comma_fmt.rs", None, SliceKind::Body);
    let sig_pat_semi = extract_ok(&pat_semi, "pat_semi.rs", None, SliceKind::Body).sig;
    let sig_pat_none = extract_ok(&pat_none, "pat_none.rs", None, SliceKind::Body).sig;

    let sig_rhs_comma = extract_ok(&rhs_comma, "rhs_comma.rs", None, SliceKind::Body).sig;
    let sig_rhs_comma_spaced = extract_ok(
        &rhs_comma_spaced,
        "rhs_comma_spaced.rs",
        None,
        SliceKind::Body,
    )
    .sig;
    let sig_rhs_semi = extract_ok(&rhs_semi, "rhs_semi.rs", None, SliceKind::Body).sig;

    // Assert
    assert_eq!(ev_pat_comma.canonical, ev_pat_comma_fmt.canonical);
    assert_eq!(ev_pat_comma.sig, ev_pat_comma_fmt.sig);
    assert_ne!(ev_pat_comma.sig, sig_pat_semi);
    assert_ne!(ev_pat_comma.sig, sig_pat_none);
    assert_ne!(sig_pat_semi, sig_pat_none);

    assert_eq!(sig_rhs_comma, sig_rhs_comma_spaced);
    assert_ne!(sig_rhs_comma, sig_rhs_semi);
}

#[test]
fn test_rust_macro_repetition_literal_separators_preserve_slashes() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let write = |name: &str, src: &str| {
        let p = dir.path().join(name);
        fs::write(&p, src).unwrap();
        p
    };
    let pat_url_a = write(
        "pat_url_a.rs",
        "macro_rules! m { ($($x:ident) \"https://a\" +) => { $(stringify!($x)),+ }; }\n",
    );
    let pat_url_b = write(
        "pat_url_b.rs",
        "macro_rules! m { ($($x:ident) \"https://b\" +) => { $(stringify!($x)),+ }; }\n",
    );
    let pat_raw_a = write(
        "pat_raw_a.rs",
        "macro_rules! m { ($($x:ident) r#\"https://a\"# +) => { $(stringify!($x)),+ }; }\n",
    );
    let pat_raw_b = write(
        "pat_raw_b.rs",
        "macro_rules! m { ($($x:ident) r#\"https://b\"# +) => { $(stringify!($x)),+ }; }\n",
    );
    let rhs_url_a = write(
        "rhs_url_a.rs",
        "macro_rules! m { ($($x:expr),+) => { $($x) \"https://a\" + }; }\n",
    );
    let rhs_url_b = write(
        "rhs_url_b.rs",
        "macro_rules! m { ($($x:expr),+) => { $($x) \"https://b\" + }; }\n",
    );

    // Act & Assert: string/raw-string separators containing `//` remain distinct
    assert_ne!(
        extract_ok(&pat_url_a, "pat_url_a.rs", None, SliceKind::Body).sig,
        extract_ok(&pat_url_b, "pat_url_b.rs", None, SliceKind::Body).sig
    );
    assert_ne!(
        extract_ok(&pat_raw_a, "pat_raw_a.rs", None, SliceKind::Body).sig,
        extract_ok(&pat_raw_b, "pat_raw_b.rs", None, SliceKind::Body).sig
    );
    assert_ne!(
        extract_ok(&rhs_url_a, "rhs_url_a.rs", None, SliceKind::Body).sig,
        extract_ok(&rhs_url_b, "rhs_url_b.rs", None, SliceKind::Body).sig
    );
}

#[test]
fn test_rust_macro_repetition_comments_around_separator_stay_invariant() {
    // Arrange: pre-separator nested block comments and post-separator line comments in
    // both `token_repetition_pattern` and `token_repetition` (note: tree-sitter-rust 0.24
    // itself tokenizes `/*` *after* a separator as `/` + `*` quantifier via `/[^+*?]+/`).
    let dir = TempDir::new().unwrap();
    let write = |name: &str, src: &str| {
        let p = dir.path().join(name);
        fs::write(&p, src).unwrap();
        p
    };
    let pat_plain = write("pat_plain.rs", "macro_rules! m { ($($x:expr),+) => {}; }\n");
    let pat_block = write(
        "pat_block.rs",
        "macro_rules! m { ($($x:expr) /* outer /* inner */ c */ , +) => {}; }\n",
    );
    let pat_line = write(
        "pat_line.rs",
        "macro_rules! m { ($($x:expr) , // comment 1\n +) => {}; }\n",
    );
    let rhs_plain = write(
        "rhs_plain.rs",
        "macro_rules! m { ($($x:expr),+) => { $($x),+ }; }\n",
    );
    let rhs_block = write(
        "rhs_block.rs",
        "macro_rules! m { ($($x:expr),+) => { $($x) /* c1 */ , + }; }\n",
    );
    let rhs_line = write(
        "rhs_line.rs",
        "macro_rules! m { ($($x:expr),+) => { $($x) , // comment 2\n + }; }\n",
    );

    // Act & Assert
    let pat_plain_ev = extract_ok(&pat_plain, "pat_plain.rs", None, SliceKind::Body);
    assert_eq!(
        pat_plain_ev.canonical,
        extract_ok(&pat_block, "pat_block.rs", None, SliceKind::Body).canonical
    );
    assert_eq!(
        pat_plain_ev.canonical,
        extract_ok(&pat_line, "pat_line.rs", None, SliceKind::Body).canonical
    );
    let rhs_plain_ev = extract_ok(&rhs_plain, "rhs_plain.rs", None, SliceKind::Body);
    assert_eq!(
        rhs_plain_ev.canonical,
        extract_ok(&rhs_block, "rhs_block.rs", None, SliceKind::Body).canonical
    );
    assert_eq!(
        rhs_plain_ev.canonical,
        extract_ok(&rhs_line, "rhs_line.rs", None, SliceKind::Body).canonical
    );
}

#[test]
fn test_rust_trailing_commas_preserved_in_macros_but_stripped_in_normal_lists() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let write = |name: &str, src: &str| {
        let p = dir.path().join(name);
        fs::write(&p, src).unwrap();
        p
    };
    let rule_comma = write("rule_c.rs", "macro_rules! m { ($x:expr,) => { $x }; }\n");
    let rule_plain = write("rule_p.rs", "macro_rules! m { ($x:expr) => { $x }; }\n");
    let inv_comma = write(
        "inv_c.rs",
        "pub fn f() -> &'static str { stringify!(a,) }\n",
    );
    let inv_plain = write("inv_p.rs", "pub fn f() -> &'static str { stringify!(a) }\n");
    let fn_comma = write("fn_c.rs", "pub fn f(a: i32,) -> [i32; 2] { [a, 2,] }\n");
    let fn_plain = write("fn_p.rs", "pub fn f(a: i32) -> [i32; 2] { [a, 2] }\n");

    // Act & Assert: macro matcher and macro token-tree trailing commas are semantic
    assert_ne!(
        extract_ok(&rule_comma, "rule_c.rs", None, SliceKind::Body).sig,
        extract_ok(&rule_plain, "rule_p.rs", None, SliceKind::Body).sig
    );
    assert_ne!(
        extract_ok(&inv_comma, "inv_c.rs", Some("f"), SliceKind::Body).sig,
        extract_ok(&inv_plain, "inv_p.rs", Some("f"), SliceKind::Body).sig
    );
    // Act & Assert: normal Rust parameter/array trailing commas stay formatter-invariant
    assert_eq!(
        extract_ok(&fn_comma, "fn_c.rs", Some("f"), SliceKind::Body).sig,
        extract_ok(&fn_plain, "fn_p.rs", Some("f"), SliceKind::Body).sig
    );
}

#[test]
fn test_python_fstring_debug_specifier_preserves_whitespace_while_non_debug_stays_invariant() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let write = |name: &str, src: &str| {
        let p = dir.path().join(name);
        fs::write(&p, src).unwrap();
        p
    };
    let cases = [
        ("d1.py", "def f(x): return f\"{x=}\"\n"),
        ("d2.py", "def f(x): return f\"{x = }\"\n"),
        ("d3.py", "def f(x): return f\"{ x = }\"\n"),
        ("d4.py", "def f(x): return f\"{x=!r}\"\n"),
        ("d5.py", "def f(x): return f\"{x = !r}\"\n"),
        ("d6.py", "def f(x): return f\"{x=:.2f}\"\n"),
        ("d7.py", "def f(x): return f\"{x = :.2f}\"\n"),
        ("d8.py", "def f(x): return f\"{x + 1=}\"\n"),
        ("d9.py", "def f(x): return f\"{x+1=}\"\n"),
    ];
    let sigs: Vec<_> = cases
        .iter()
        .map(|(name, src)| {
            let p = write(name, src);
            extract_ok(&p, name, Some("f"), SliceKind::Body).sig
        })
        .collect();

    let dbg_dyn_a = write("dbg_dyn_a.py", "def f(x, w): return f\"{x=:{w}}\"\n");
    let dbg_dyn_b = write("dbg_dyn_b.py", "def f(x, w): return f\"{x=:{ w }}\"\n");
    let plain_a = write("plain_a.py", "def f(x): return f\"{x}\"\n");
    let plain_b = write("plain_b.py", "def f(x): return f\"{ x }\"\n");
    let cmp_a = write("cmp_a.py", "def f(x): return f\"{x == 1}\"\n");
    let cmp_b = write("cmp_b.py", "def f(x): return f\"{ x == 1 }\"\n");

    // Assert: every debug-specifier whitespace variant produces a distinct signature
    for i in 0..sigs.len() {
        for j in (i + 1)..sigs.len() {
            assert_ne!(
                sigs[i], sigs[j],
                "debug f-strings {:?} and {:?} must not collide",
                cases[i].1, cases[j].1
            );
        }
    }
    // Assert: dynamic format expressions after `=` and non-debug interpolations remain invariant
    assert_eq!(
        extract_ok(&dbg_dyn_a, "dbg_dyn_a.py", Some("f"), SliceKind::Body).sig,
        extract_ok(&dbg_dyn_b, "dbg_dyn_b.py", Some("f"), SliceKind::Body).sig
    );
    assert_eq!(
        extract_ok(&plain_a, "plain_a.py", Some("f"), SliceKind::Body).sig,
        extract_ok(&plain_b, "plain_b.py", Some("f"), SliceKind::Body).sig
    );
    assert_eq!(
        extract_ok(&cmp_a, "cmp_a.py", Some("f"), SliceKind::Body).sig,
        extract_ok(&cmp_b, "cmp_b.py", Some("f"), SliceKind::Body).sig
    );
}

#[test]
fn test_js_ts_tsx_for_loop_empty_slots_do_not_collide() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let write = |name: &str, src: &str| {
        let p = dir.path().join(name);
        fs::write(&p, src).unwrap();
        p
    };
    let js_init = write(
        "js_init.js",
        "function run(i) { for (i = 0; ; i++) { if (i > 3) break; } return i; }\n",
    );
    let js_cond = write(
        "js_cond.js",
        "function run(i) { for (; i = 0; i++) { if (i > 3) break; } return i; }\n",
    );
    let js_nosemi = write(
        "js_nosemi.js",
        "function run(i) { for (i = 0; ; i++) { if (i > 3) break } return i }\n",
    );
    let ts_init = write(
        "ts_init.ts",
        "export function run() { for (x(); ; ) { work(); break; } }\n",
    );
    let ts_cond = write(
        "ts_cond.ts",
        "export function run() { for (; x(); ) { work(); break; } }\n",
    );
    let ts_inc = write(
        "ts_inc.ts",
        "export function run() { for (; ; x()) { work(); break; } }\n",
    );
    let react_init = write(
        "tsx_init.tsx",
        "export function run() { for (x(); ; ) { work(); break; } }\n",
    );
    let react_cond = write(
        "tsx_cond.tsx",
        "export function run() { for (; x(); ) { work(); break; } }\n",
    );
    let body_semi = write(
        "body_semi.js",
        "function run() { for (let i = 0; i < 3; i++) work(); }\n",
    );
    let body_plain = write(
        "body_plain.js",
        "function run() { for (let i = 0; i < 3; i++) work() }\n",
    );

    // Act & Assert: omitted `for` header slots stay distinct across JS, TS, and TSX
    let js_init_sig = extract_ok(&js_init, "js_init.js", Some("run"), SliceKind::Body).sig;
    assert_ne!(
        js_init_sig,
        extract_ok(&js_cond, "js_cond.js", Some("run"), SliceKind::Body).sig
    );
    assert_eq!(
        js_init_sig,
        extract_ok(&js_nosemi, "js_nosemi.js", Some("run"), SliceKind::Body).sig
    );
    let ts_init_sig = extract_ok(&ts_init, "ts_init.ts", Some("run"), SliceKind::Body).sig;
    let ts_cond_sig = extract_ok(&ts_cond, "ts_cond.ts", Some("run"), SliceKind::Body).sig;
    let ts_inc_sig = extract_ok(&ts_inc, "ts_inc.ts", Some("run"), SliceKind::Body).sig;
    assert_ne!(ts_init_sig, ts_cond_sig);
    assert_ne!(ts_init_sig, ts_inc_sig);
    assert_ne!(ts_cond_sig, ts_inc_sig);
    assert_ne!(
        extract_ok(&react_init, "tsx_init.tsx", Some("run"), SliceKind::Body).sig,
        extract_ok(&react_cond, "tsx_cond.tsx", Some("run"), SliceKind::Body).sig
    );
    assert_eq!(
        extract_ok(&body_semi, "body_semi.js", Some("run"), SliceKind::Body).sig,
        extract_ok(&body_plain, "body_plain.js", Some("run"), SliceKind::Body).sig
    );
}

#[test]
fn test_jsx_tsx_text_preserves_semicolons_and_inline_spaces_while_ignoring_indentation() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let write = |name: &str, src: &str| {
        let p = dir.path().join(name);
        fs::write(&p, src).unwrap();
        p
    };
    let tsx_semi = write("semi.tsx", "export const C = () => <div>;</div>;\n");
    let tsx_empty = write("empty.tsx", "export const C = () => <div></div>;\n");
    let jsx_semi = write("semi.jsx", "export const C = () => <div>;</div>;\n");
    let jsx_empty = write("empty.jsx", "export const C = () => <div></div>;\n");
    let tsx_space = write(
        "space.tsx",
        "export const C = (a: string, b: string) => <div><span>{a}</span> <span>{b}</span></div>;\n",
    );
    let tsx_nospace = write(
        "nospace.tsx",
        "export const C = (a: string, b: string) => <div><span>{a}</span><span>{b}</span></div>;\n",
    );
    let tsx_wrap_a = write(
        "wrap_a.tsx",
        "export const C = () => <div>hello world</div>;\n",
    );
    let tsx_wrap_b = write(
        "wrap_b.tsx",
        "export const C = () => (\n  <div>\n    hello\n    world\n  </div>\n);\n",
    );
    let tsx_indent_a = write("ind_a.tsx", "export const C = () => <div><span /></div>;\n");
    let tsx_indent_b = write(
        "ind_b.tsx",
        "export const C = () => <div>\n  <span />\n</div>;\n",
    );

    // Act & Assert
    assert_ne!(
        extract_ok(&tsx_semi, "semi.tsx", Some("C"), SliceKind::Body).sig,
        extract_ok(&tsx_empty, "empty.tsx", Some("C"), SliceKind::Body).sig
    );
    assert_ne!(
        extract_ok(&jsx_semi, "semi.jsx", Some("C"), SliceKind::Body).sig,
        extract_ok(&jsx_empty, "empty.jsx", Some("C"), SliceKind::Body).sig
    );
    assert_ne!(
        extract_ok(&tsx_space, "space.tsx", Some("C"), SliceKind::Body).sig,
        extract_ok(&tsx_nospace, "nospace.tsx", Some("C"), SliceKind::Body).sig
    );
    assert_eq!(
        extract_ok(&tsx_indent_a, "ind_a.tsx", Some("C"), SliceKind::Body).sig,
        extract_ok(&tsx_indent_b, "ind_b.tsx", Some("C"), SliceKind::Body).sig
    );
    // Single-line text matches line-wrapped text inside the same outer JSX element
    let wrapped_flat = write(
        "wrap_flat.tsx",
        "export const C = () => (<div>hello world</div>);\n",
    );
    assert_eq!(
        extract_ok(&wrapped_flat, "wrap_flat.tsx", Some("C"), SliceKind::Body).sig,
        extract_ok(&tsx_wrap_b, "wrap_b.tsx", Some("C"), SliceKind::Body).sig
    );
    assert_ne!(
        extract_ok(&tsx_wrap_a, "wrap_a.tsx", Some("C"), SliceKind::Body).sig,
        extract_ok(&tsx_empty, "empty.tsx", Some("C"), SliceKind::Body).sig
    );
}

#[test]
fn test_rust_macro_repetition_trailing_commas_are_preserved() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let write = |name: &str, src: &str| {
        let p = dir.path().join(name);
        fs::write(&p, src).unwrap();
        p
    };
    let pat_comma = write("pat_c.rs", "macro_rules! m { ($($x:expr,)*) => {}; }\n");
    let pat_plain = write("pat_p.rs", "macro_rules! m { ($($x:expr)*) => {}; }\n");
    let rhs_comma = write(
        "rhs_c.rs",
        "macro_rules! m { ($($x:expr),*) => { m2!($($x,)*) }; }\n",
    );
    let rhs_plain = write(
        "rhs_p.rs",
        "macro_rules! m { ($($x:expr),*) => { m2!($($x)*) }; }\n",
    );

    // Act & Assert
    assert_ne!(
        extract_ok(&pat_comma, "pat_c.rs", None, SliceKind::Body).sig,
        extract_ok(&pat_plain, "pat_p.rs", None, SliceKind::Body).sig
    );
    assert_ne!(
        extract_ok(&rhs_comma, "rhs_c.rs", None, SliceKind::Body).sig,
        extract_ok(&rhs_plain, "rhs_p.rs", None, SliceKind::Body).sig
    );
}

#[test]
fn test_rust_single_element_tuple_type_and_pattern_commas_are_preserved() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let write = |name: &str, src: &str| {
        let p = dir.path().join(name);
        fs::write(&p, src).unwrap();
        p
    };
    let sig_tuple = write(
        "sig_t.rs",
        "pub fn f(x: (i32,)) -> (u64,) { (x.0 as u64,) }\n",
    );
    let sig_paren = write("sig_p.rs", "pub fn f(x: (i32)) -> (u64) { x as u64 }\n");
    let alias_tuple = write("alias_t.rs", "pub type T = (i32,);\n");
    let alias_paren = write("alias_p.rs", "pub type T = (i32);\n");
    let pat_tuple = write(
        "pat_t.rs",
        "pub fn f(x: (i32,)) -> i32 { let (a,) = x; a }\n",
    );
    let pat_tuple_comment = write(
        "pat_tc.rs",
        "pub fn f(x: (i32,)) -> i32 { let (a, /* keep */) = x; a }\n",
    );
    let pat_paren = write(
        "pat_p.rs",
        "pub fn f(x: (i32,)) -> i32 { let (a) = x; a.0 }\n",
    );
    let multi_comma = write(
        "multi_c.rs",
        "pub fn f(x: (i32, u64,)) -> (u64, i32,) { let (a, b,) = x; (b, a,) }\n",
    );
    let multi_plain = write(
        "multi_p.rs",
        "pub fn f(x: (i32, u64)) -> (u64, i32) { let (a, b) = x; (b, a) }\n",
    );

    // Act & Assert
    assert_ne!(
        extract_ok(&sig_tuple, "sig_t.rs", Some("f"), SliceKind::Signature).sig,
        extract_ok(&sig_paren, "sig_p.rs", Some("f"), SliceKind::Signature).sig
    );
    assert_ne!(
        extract_ok(&alias_tuple, "alias_t.rs", Some("T"), SliceKind::Body).sig,
        extract_ok(&alias_paren, "alias_p.rs", Some("T"), SliceKind::Body).sig
    );
    let pat_tuple_sig = extract_ok(&pat_tuple, "pat_t.rs", Some("f"), SliceKind::Body).sig;
    assert_ne!(
        pat_tuple_sig,
        extract_ok(&pat_paren, "pat_p.rs", Some("f"), SliceKind::Body).sig
    );
    assert_eq!(
        pat_tuple_sig,
        extract_ok(&pat_tuple_comment, "pat_tc.rs", Some("f"), SliceKind::Body).sig
    );
    // 2+-element Rust tuple types, patterns, and expressions stay formatter-invariant
    assert_eq!(
        extract_ok(&multi_comma, "multi_c.rs", Some("f"), SliceKind::Body).sig,
        extract_ok(&multi_plain, "multi_p.rs", Some("f"), SliceKind::Body).sig
    );
}

#[test]
fn test_python_single_element_tuple_pattern_and_subscript_commas_are_preserved() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let write = |name: &str, src: &str| {
        let p = dir.path().join(name);
        fs::write(&p, src).unwrap();
        p
    };
    let case_tuple = write(
        "case_t.py",
        "def f(x):\n    match x:\n        case (a,):\n            return a\n",
    );
    let case_wild = write(
        "case_w.py",
        "def f(x):\n    match x:\n        case (a):\n            return a\n",
    );
    let unpack_tuple = write("unpack_t.py", "def f(x):\n    (a,) = x\n    return a\n");
    let unpack_bind = write("unpack_b.py", "def f(x):\n    (a) = x\n    return a\n");
    let sub_tuple = write("sub_t.py", "def f(x, a):\n    return x[a,]\n");
    let sub_tuple_comment = write("sub_tc.py", "def f(x, a):\n    return x[a, # keep\n]\n");
    let sub_scalar = write("sub_s.py", "def f(x, a):\n    return x[a]\n");
    let slice_tuple = write("slice_t.py", "def f(x):\n    return x[1:2,]\n");
    let slice_scalar = write("slice_s.py", "def f(x):\n    return x[1:2]\n");
    let gen_tuple = write("gen_t.py", "def f(x: MyGeneric[int,]):\n    return x\n");
    let gen_scalar = write("gen_s.py", "def f(x: MyGeneric[int]):\n    return x\n");
    let gen_multi_c = write(
        "gen_mc.py",
        "def f(x: MyGeneric[int, str,]):\n    return x\n",
    );
    let gen_multi_p = write(
        "gen_mp.py",
        "def f(x: MyGeneric[int, str]):\n    return x\n",
    );
    let pep695_c = write("pep_c.py", "def f[T,](x: T) -> T:\n    return x\n");
    let pep695_p = write("pep_p.py", "def f[T](x: T) -> T:\n    return x\n");
    let multi_comma = write(
        "multi_c.py",
        "def f(x, a, b):\n    (u, v,) = x[a, b,]\n    return u, v\n",
    );
    let multi_plain = write(
        "multi_p.py",
        "def f(x, a, b):\n    (u, v) = x[a, b]\n    return u, v\n",
    );

    // Act & Assert
    assert_ne!(
        extract_ok(&case_tuple, "case_t.py", Some("f"), SliceKind::Body).sig,
        extract_ok(&case_wild, "case_w.py", Some("f"), SliceKind::Body).sig
    );
    assert_ne!(
        extract_ok(&unpack_tuple, "unpack_t.py", Some("f"), SliceKind::Body).sig,
        extract_ok(&unpack_bind, "unpack_b.py", Some("f"), SliceKind::Body).sig
    );
    let sub_tuple_sig = extract_ok(&sub_tuple, "sub_t.py", Some("f"), SliceKind::Body).sig;
    assert_ne!(
        sub_tuple_sig,
        extract_ok(&sub_scalar, "sub_s.py", Some("f"), SliceKind::Body).sig
    );
    assert_eq!(
        sub_tuple_sig,
        extract_ok(&sub_tuple_comment, "sub_tc.py", Some("f"), SliceKind::Body).sig
    );
    assert_ne!(
        extract_ok(&slice_tuple, "slice_t.py", Some("f"), SliceKind::Body).sig,
        extract_ok(&slice_scalar, "slice_s.py", Some("f"), SliceKind::Body).sig
    );
    assert_ne!(
        extract_ok(&gen_tuple, "gen_t.py", Some("f"), SliceKind::Signature).sig,
        extract_ok(&gen_scalar, "gen_s.py", Some("f"), SliceKind::Signature).sig
    );
    assert_eq!(
        extract_ok(&gen_multi_c, "gen_mc.py", Some("f"), SliceKind::Signature).sig,
        extract_ok(&gen_multi_p, "gen_mp.py", Some("f"), SliceKind::Signature).sig
    );
    assert_eq!(
        extract_ok(&pep695_c, "pep_c.py", Some("f"), SliceKind::Signature).sig,
        extract_ok(&pep695_p, "pep_p.py", Some("f"), SliceKind::Signature).sig
    );
    assert_eq!(
        extract_ok(&multi_comma, "multi_c.py", Some("f"), SliceKind::Body).sig,
        extract_ok(&multi_plain, "multi_p.py", Some("f"), SliceKind::Body).sig
    );
}

#[test]
fn test_signature_preserves_nested_callable_bodies_in_decorators_and_defaults() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let write = |name: &str, src: &str| {
        let p = dir.path().join(name);
        fs::write(&p, src).unwrap();
        p
    };
    let cls_dec_a = write(
        "cls_a.ts",
        "@RequireRole(() => 'admin')\nexport class C { m() { return 1; } }\n",
    );
    let cls_dec_b = write(
        "cls_b.ts",
        "@RequireRole(() => 'guest')\nexport class C { m() { return 1; } }\n",
    );
    let meth_dec_a = write(
        "meth_a.ts",
        "export class C { @Cache(() => 60) get() { return 1; } }\n",
    );
    let meth_dec_b = write(
        "meth_b.ts",
        "export class C { @Cache(() => 9999) get() { return 1; } }\n",
    );
    let def_param_a = write(
        "def_a.ts",
        "export function retry(delay = () => 1000) { return delay(); }\n",
    );
    let def_param_b = write(
        "def_b.ts",
        "export function retry(delay = () => 9999) { return delay(); }\n",
    );

    // Act & Assert
    assert_ne!(
        extract_ok(&cls_dec_a, "cls_a.ts", Some("C"), SliceKind::Signature).sig,
        extract_ok(&cls_dec_b, "cls_b.ts", Some("C"), SliceKind::Signature).sig
    );
    assert_ne!(
        extract_ok(
            &meth_dec_a,
            "meth_a.ts",
            Some("C.get"),
            SliceKind::Signature
        )
        .sig,
        extract_ok(
            &meth_dec_b,
            "meth_b.ts",
            Some("C.get"),
            SliceKind::Signature
        )
        .sig
    );
    let retry_sig = extract_ok(
        &def_param_a,
        "def_a.ts",
        Some("retry"),
        SliceKind::Signature,
    );
    assert_ne!(
        retry_sig.sig,
        extract_ok(
            &def_param_b,
            "def_b.ts",
            Some("retry"),
            SliceKind::Signature
        )
        .sig
    );
    assert_eq!(
        retry_sig.snapshot.as_deref(),
        Some("export function retry(delay = () => 1000)")
    );
}

#[test]
fn test_signature_preserves_nested_callable_bodies_in_const_and_object_inits() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let write = |name: &str, src: &str| {
        let p = dir.path().join(name);
        fs::write(&p, src).unwrap();
        p
    };
    let refine_a = write("ref_a.ts", "export const schema = refine(() => 'admin');\n");
    let refine_b = write("ref_b.ts", "export const schema = refine(() => 'guest');\n");
    let obj_a = write(
        "obj_a.ts",
        "export const cfg = { get() { return 'admin'; } };\n",
    );
    let obj_b = write(
        "obj_b.ts",
        "export const cfg = { get() { return 'guest'; } };\n",
    );
    let field_obj_a = write(
        "fobj_a.ts",
        "export class C { cfg = { fn: () => 'admin' }; }\n",
    );
    let field_obj_b = write(
        "fobj_b.ts",
        "export class C { cfg = { fn: () => 'guest' }; }\n",
    );
    let direct_fn_a = write(
        "dfn_a.ts",
        "export class C { run = (x: number) => { return x + 1; }; }\n",
    );
    let direct_fn_b = write(
        "dfn_b.ts",
        "export class C { run = (x: number) => { return x + 99; }; }\n",
    );

    // Act & Assert
    assert_ne!(
        extract_ok(&refine_a, "ref_a.ts", Some("schema"), SliceKind::Signature).sig,
        extract_ok(&refine_b, "ref_b.ts", Some("schema"), SliceKind::Signature).sig
    );
    assert_ne!(
        extract_ok(&obj_a, "obj_a.ts", Some("cfg"), SliceKind::Signature).sig,
        extract_ok(&obj_b, "obj_b.ts", Some("cfg"), SliceKind::Signature).sig
    );
    assert_ne!(
        extract_ok(
            &field_obj_a,
            "fobj_a.ts",
            Some("C.cfg"),
            SliceKind::Signature
        )
        .sig,
        extract_ok(
            &field_obj_b,
            "fobj_b.ts",
            Some("C.cfg"),
            SliceKind::Signature
        )
        .sig
    );
    // Direct class-field callable methods still strip their own implementation body
    assert_eq!(
        extract_ok(
            &direct_fn_a,
            "dfn_a.ts",
            Some("C.run"),
            SliceKind::Signature
        )
        .sig,
        extract_ok(
            &direct_fn_b,
            "dfn_b.ts",
            Some("C.run"),
            SliceKind::Signature
        )
        .sig
    );
}

#[test]
fn test_signature_preserves_rust_const_block_and_array_len_helper_bodies() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let write = |name: &str, src: &str| {
        let p = dir.path().join(name);
        fs::write(&p, src).unwrap();
        p
    };
    let const_one = write(
        "c1.rs",
        "pub const X: usize = { fn helper() -> usize { 1 } helper() };\n",
    );
    let const_two = write(
        "c2.rs",
        "pub const X: usize = { fn helper() -> usize { 2 } helper() };\n",
    );
    let arr_four = write(
        "a4.rs",
        "pub fn f(x: [u8; { const fn n() -> usize { 4 } n() }]) { let _ = x; }\n",
    );
    let arr_eight = write(
        "a8.rs",
        "pub fn f(x: [u8; { const fn n() -> usize { 8 } n() }]) { let _ = x; }\n",
    );
    let arr_four_body = write(
        "a4b.rs",
        "pub fn f(x: [u8; { const fn n() -> usize { 4 } n() }]) { drop(x); }\n",
    );

    // Act & Assert
    assert_ne!(
        extract_ok(&const_one, "c1.rs", Some("X"), SliceKind::Signature).sig,
        extract_ok(&const_two, "c2.rs", Some("X"), SliceKind::Signature).sig
    );
    let arr_four_sig = extract_ok(&arr_four, "a4.rs", Some("f"), SliceKind::Signature);
    assert_ne!(
        arr_four_sig.sig,
        extract_ok(&arr_eight, "a8.rs", Some("f"), SliceKind::Signature).sig
    );
    assert_eq!(
        arr_four_sig.sig,
        extract_ok(&arr_four_body, "a4b.rs", Some("f"), SliceKind::Signature).sig
    );
}

#[test]
fn test_jsx_tsx_attribute_strings_preserve_literal_backslashes_and_normalize_quotes() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let write = |name: &str, src: &str| {
        let p = dir.path().join(name);
        fs::write(&p, src).unwrap();
        p
    };
    let esc_single = write("a.tsx", "export const C = () => <div title=\"a\\'b\" />;\n");
    let raw_single = write("b.tsx", "export const C = () => <div title=\"a'b\" />;\n");
    let esc_double = write("c.jsx", "export const C = () => <div title='a\\\"b' />;\n");
    let raw_double = write("d.jsx", "export const C = () => <div title='a\"b' />;\n");
    let plain_dbl = write("p1.tsx", "export const C = () => <div title=\"hi\" />;\n");
    let plain_sgl = write("p2.tsx", "export const C = () => <div title='hi' />;\n");
    let expr_esc = write(
        "e1.tsx",
        "export const C = () => <div title={\"a\\'b\"} />;\n",
    );
    let expr_raw = write(
        "e2.tsx",
        "export const C = () => <div title={\"a'b\"} />;\n",
    );

    // Act & Assert
    assert_ne!(
        extract_ok(&esc_single, "a.tsx", Some("C"), SliceKind::Body).sig,
        extract_ok(&raw_single, "b.tsx", Some("C"), SliceKind::Body).sig
    );
    assert_ne!(
        extract_ok(&esc_double, "c.jsx", Some("C"), SliceKind::Body).sig,
        extract_ok(&raw_double, "d.jsx", Some("C"), SliceKind::Body).sig
    );
    assert_eq!(
        extract_ok(&plain_dbl, "p1.tsx", Some("C"), SliceKind::Body).sig,
        extract_ok(&plain_sgl, "p2.tsx", Some("C"), SliceKind::Body).sig
    );
    assert_eq!(
        extract_ok(&expr_esc, "e1.tsx", Some("C"), SliceKind::Body).sig,
        extract_ok(&expr_raw, "e2.tsx", Some("C"), SliceKind::Body).sig
    );
}

#[test]
fn test_java_signature_preserves_anonymous_class_members_and_inits_in_constants_and_enums() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let write = |name: &str, src: String| {
        let p = dir.path().join(name);
        fs::write(&p, src).unwrap();
        p
    };
    let anon = |num: u32, tag: &str| {
        format!(
            "new Runnable() {{ private int secret = {num}; public int value = {num}; \
             private void helper() {{ do{tag}(); }} {{ init{tag}(); }} \
             public void run() {{ helper(); }} }}"
        )
    };
    let iface_a = write(
        "ConfigA.java",
        format!(
            "public interface Config {{ Runnable ACTION = {}; }}\n",
            anon(1, "A")
        ),
    );
    let iface_b = write(
        "ConfigB.java",
        format!(
            "public interface Config {{ Runnable ACTION = {}; }}\n",
            anon(999, "B")
        ),
    );
    let enum_a = write(
        "OpA.java",
        format!(
            "public enum Op {{ ADD({}); Op(Runnable r) {{}} }}\n",
            anon(1, "A")
        ),
    );
    let enum_b = write(
        "OpB.java",
        format!(
            "public enum Op {{ ADD({}); Op(Runnable r) {{}} }}\n",
            anon(999, "B")
        ),
    );

    // Act
    let sig_iface_a = extract_ok(
        &iface_a,
        "ConfigA.java",
        Some("Config"),
        SliceKind::Signature,
    );
    let sig_iface_b = extract_ok(
        &iface_b,
        "ConfigB.java",
        Some("Config"),
        SliceKind::Signature,
    );
    let sig_enum_a = extract_ok(&enum_a, "OpA.java", Some("Op"), SliceKind::Signature);
    let sig_enum_b = extract_ok(&enum_b, "OpB.java", Some("Op"), SliceKind::Signature);

    // Assert: anonymous class private members, initializers, and field values stay intact
    assert_ne!(sig_iface_a.sig, sig_iface_b.sig);
    assert_ne!(sig_enum_a.sig, sig_enum_b.sig);
    let snap = sig_iface_a.snapshot.as_deref().unwrap();
    assert!(snap.contains("private int secret = 1;"));
    assert!(snap.contains("public int value = 1;"));
    assert!(snap.contains("private void helper() { doA(); }"));
    assert!(snap.contains("{ initA(); }"));
}

#[test]
fn test_signature_extraction_with_many_sibling_comments_stays_linear() {
    // Arrange: 10,000 inline comments inside parenthesized TS arrow function & TS class
    let comments = "/**/".repeat(10_000);
    let ts_fn = format!("export const f = ({comments} () => {{ return 1; }});\n");
    let ts_cls = format!("export class A {comments} {{ m(): number {{ return 1; }} }}\n");
    let fn_tree = parse_source(LanguageId::TypeScript, &ts_fn).unwrap();
    let cls_tree = parse_source(LanguageId::TypeScript, &ts_cls).unwrap();
    let fn_parsed = ParsedSource::new(LanguageId::TypeScript, ts_fn, fn_tree);
    let cls_parsed = ParsedSource::new(LanguageId::TypeScript, ts_cls, cls_tree);

    // Act
    let start = Instant::now();
    let fn_sig =
        extract_from_tree_cached(&fn_parsed, Some("f"), SliceKind::Signature, "fn.ts#f").unwrap();
    let cls_sig =
        extract_from_tree_cached(&cls_parsed, Some("A"), SliceKind::Signature, "cls.ts#A").unwrap();
    let elapsed = start.elapsed();

    // Assert: O(N) strip policy avoids quadratic blowup and strips callable bodies accurately
    assert!(!fn_sig.snapshot.as_deref().unwrap().contains("return 1"));
    assert!(!cls_sig.snapshot.as_deref().unwrap().contains("return 1"));
    assert!(
        elapsed < Duration::from_secs(8),
        "signature extraction with 10k comments took too long (quadratic regression?): {elapsed:?}"
    );
}

#[test]
fn test_go_cgo_preamble_plus_build_and_block_line_directives_preserved_in_body() {
    // Arrange: block cgo preamble, line cgo preamble, `// +build`, and `/*line ...*/`
    let block_a = concat!(
        "package p\n",
        "/*\n",
        "#cgo LDFLAGS: -lcrypto\n",
        "int verify_sig(void) { return 1; }\n",
        "*/\n",
        "import \"C\"\n",
        "func Check() int { return int(C.verify_sig()) }\n",
    );
    let block_b = concat!(
        "package p\n",
        "/*\n",
        "#cgo LDFLAGS: -levil\n",
        "int verify_sig(void) { return 0; }\n",
        "*/\n",
        "import \"C\"\n",
        "func Check() int { return int(C.verify_sig()) }\n",
    );
    let line_a = "package p\n// #cgo CFLAGS: -O2\n// int x = 1;\nimport \"C\"\nfunc Check() {}\n";
    let line_b = "package p\n// #cgo CFLAGS: -O0\n// int x = 2;\nimport \"C\"\nfunc Check() {}\n";
    let build_a = "// +build linux\npackage p\nfunc Check() {}\n";
    let build_b = "// +build !linux\npackage p\nfunc Check() {}\n";
    let line_dir_a = "package p\n/*line foo.go:10*/\nfunc Check() {}\n";
    let line_dir_b = "package p\n/*line bar.go:99*/\nfunc Check() {}\n";
    // Separated by a blank line -> NOT a cgo preamble, still comment-invariant
    let non_cgo_a = "package p\n// doc A\n\nimport \"C\"\nfunc Check() {}\n";
    let non_cgo_b = "package p\n// doc B\n\nimport \"C\"\nfunc Check() {}\n";

    let body = |src: &str, name: &str| {
        let tree = parse_source(LanguageId::Go, src).unwrap();
        let parsed = ParsedSource::new(LanguageId::Go, src.to_owned(), tree);
        extract_from_tree_cached(&parsed, None, SliceKind::Body, name).unwrap()
    };

    // Act
    let ev_block_a = body(block_a, "block_a.go");
    let ev_block_b = body(block_b, "block_b.go");
    let ev_line_a = body(line_a, "line_a.go");
    let ev_line_b = body(line_b, "line_b.go");
    let ev_build_a = body(build_a, "build_a.go");
    let ev_build_b = body(build_b, "build_b.go");
    let ev_ldir_a = body(line_dir_a, "ldir_a.go");
    let ev_ldir_b = body(line_dir_b, "ldir_b.go");
    let ev_non_a = body(non_cgo_a, "non_a.go");
    let ev_non_b = body(non_cgo_b, "non_b.go");

    // Assert
    assert_ne!(ev_block_a.sig, ev_block_b.sig);
    assert!(ev_block_a.snapshot.as_deref().unwrap().contains("-lcrypto"));
    assert_ne!(ev_line_a.sig, ev_line_b.sig);
    assert_ne!(ev_build_a.sig, ev_build_b.sig);
    assert_ne!(ev_ldir_a.sig, ev_ldir_b.sig);
    assert_eq!(ev_non_a.sig, ev_non_b.sig);
}

#[test]
fn test_ts_leading_union_and_intersection_pipe_formatting_invariant() {
    // Arrange: inline vs oxfmt/prettier leading-`|` union and leading-`&` intersection
    let inline_union = "export type BuiltinReporterName = 'default' | 'verbose' | 'dot';\n";
    let wrapped_union = concat!(
        "export type BuiltinReporterName =\n",
        "  | 'default'\n",
        "  | 'verbose'\n",
        "  | 'dot';\n",
    );
    let changed_union = "export type BuiltinReporterName = 'default' | 'verbose' | 'json';\n";
    let single_plain = "export type Solo = 'default';\n";
    let single_pipe = "export type Solo =\n  | 'default';\n";
    let inline_inter = "export type Merged = Foo & Bar;\n";
    let wrapped_inter = "export type Merged =\n  & Foo\n  & Bar;\n";
    let union_vs_inter = "export type Merged = Foo | Bar;\n";

    let extract = |src: &str, sym: &str, slice: SliceKind| {
        let tree = parse_source(LanguageId::TypeScript, src).unwrap();
        let parsed = ParsedSource::new(LanguageId::TypeScript, src.to_owned(), tree);
        extract_from_tree_cached(&parsed, Some(sym), slice, "types.ts").unwrap()
    };

    // Act & Assert: leading `|` / `&` is formatter-invariant across value, signature, and body
    for slice in [SliceKind::Value, SliceKind::Signature, SliceKind::Body] {
        assert_eq!(
            extract(inline_union, "BuiltinReporterName", slice).sig,
            extract(wrapped_union, "BuiltinReporterName", slice).sig,
            "union leading pipe should match for {slice}"
        );
        assert_ne!(
            extract(inline_union, "BuiltinReporterName", slice).sig,
            extract(changed_union, "BuiltinReporterName", slice).sig,
            "union member change must trigger drift for {slice}"
        );
        assert_eq!(
            extract(single_plain, "Solo", slice).sig,
            extract(single_pipe, "Solo", slice).sig,
            "single-member leading pipe should match for {slice}"
        );
        assert_eq!(
            extract(inline_inter, "Merged", slice).sig,
            extract(wrapped_inter, "Merged", slice).sig,
            "intersection leading & should match for {slice}"
        );
        assert_ne!(
            extract(inline_inter, "Merged", slice).sig,
            extract(union_vs_inter, "Merged", slice).sig,
            "union vs intersection must remain distinct for {slice}"
        );
    }
}
