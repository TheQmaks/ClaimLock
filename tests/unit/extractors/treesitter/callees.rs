use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use tempfile::TempDir;

use super::{MAX_DOT_CHAIN_SEGMENTS, extract_call_target};
use crate::errors::ClaimLockError;
use crate::extractors::languages::{LanguageId, MAX_AST_DEPTH, parse_source};
use crate::extractors::treesitter::import_lookup::ImportLookup;
use crate::extractors::treesitter::tests::{TreeSitterExtractor, extract_ok};
use crate::models::{IssueKind, SliceKind};

#[test]
fn test_go_generic_call_deps_and_qualified_type_imports() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let go_f = dir.path().join("client.go");
    fs::write(
        &go_f,
        concat!(
            "package api\n",
            "import (\n",
            "    \"errors\"\n",
            "    ghAPI \"github.com/cli/go-gh/v2/pkg/api\"\n",
            "    \"github.com/spf13/cobra\"\n",
            ")\n",
            "func handleResponse(err error, o Opt, handlers []func()) {\n",
            "    _, _ = errors.AsType[*ghAPI.HTTPError](err)\n",
            "    _ = None[int]()\n",
            "    _ = o.Some[string](\"x\")\n",
            "    _ = Map[int, string](1, \"a\")\n",
            "    _ = &cobra.Command{}\n",
            "    handlers[0]()\n",
            "    _ = []byte(\"hi\")\n",
            "}\n",
        ),
    )
    .unwrap();

    // Act
    let deps = extract_ok(&go_f, "client.go", Some("handleResponse"), SliceKind::Deps);

    // Assert
    let lines: Vec<&str> = deps.canonical.lines().collect();
    assert!(lines.contains(&"call:errors.AsType"), "got: {lines:?}");
    assert!(lines.contains(&"call:None"), "got: {lines:?}");
    assert!(lines.contains(&"call:*.Some"), "got: {lines:?}");
    assert!(lines.contains(&"call:Map"), "got: {lines:?}");
    assert!(lines.contains(&"import:errors"), "got: {lines:?}");
    assert!(
        lines.contains(&"import:github.com/cli/go-gh/v2/pkg/api"),
        "got: {lines:?}"
    );
    assert!(
        lines.contains(&"import:github.com/spf13/cobra"),
        "got: {lines:?}"
    );
    assert!(
        !lines
            .iter()
            .any(|l| l.contains("handlers") || l.contains("byte")),
        "slice call/conversion should not emit bogus calls; got: {lines:?}"
    );
}

fn write_java_edge_fixture(dir: &Path) -> PathBuf {
    let java_f = dir.join("Edge.java");
    fs::write(
        &java_f,
        concat!(
            "package com.example;\n",
            "import java.io.*;\n",
            "import java.nio.charset.*;\n",
            "import static java.util.Collections.*;\n",
            "import java.util.Map;\n",
            "import java.util.Objects;\n",
            "import com.other.Entry;\n",
            "import com.pkg.Outer;\n",
            "import com.pkg.Foo;\n",
            "public class Edge {\n",
            "    void parse(java.util.Date d) {}\n",
            "    void parse(java.sql.Date d) {}\n",
            "    Map.Entry<String, Integer> noWildcard(java.util.List<String> items) {\n",
            "        items.stream().filter(Objects /* chk */ ::nonNull);\n",
            "        new Outer<String>.Inner<Integer>();\n",
            "        java.util.function.IntFunction<Foo[]> f = Foo[]::new;\n",
            "        return null;\n",
            "    }\n",
            "    Object usesFieldAndStaticConst() {\n",
            "        Object c = StandardCharsets.UTF_8;\n",
            "        return EMPTY_LIST;\n",
            "    }\n",
            "}\n",
        ),
    )
    .unwrap();
    java_f
}

#[test]
fn test_java_review_edge_cases_scoped_types_wildcards_and_ctors() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let java_f = write_java_edge_fixture(dir.path());

    // Act
    let util_d = extract_ok(
        &java_f,
        "Edge.java",
        Some("Edge.parse(java.util.Date)"),
        SliceKind::Signature,
    );
    let sql_d = extract_ok(
        &java_f,
        "Edge.java",
        Some("Edge.parse(java.sql.Date)"),
        SliceKind::Signature,
    );
    let ambig_d = TreeSitterExtractor.extract(
        &java_f,
        "Edge.java",
        Some("Edge.parse(Date)"),
        SliceKind::Signature,
    );
    let no_wc = extract_ok(
        &java_f,
        "Edge.java",
        Some("Edge.noWildcard"),
        SliceKind::Deps,
    );
    let field_wc = extract_ok(
        &java_f,
        "Edge.java",
        Some("Edge.usesFieldAndStaticConst"),
        SliceKind::Deps,
    );

    // Assert
    assert_ne!(util_d.sig, sql_d.sig);
    assert!(matches!(
        ambig_d,
        Err(ClaimLockError::TargetResolution {
            kind: IssueKind::AmbiguousTarget,
            ..
        })
    ));
    let no_wc_lines: Vec<&str> = no_wc.canonical.lines().collect();
    assert!(
        !no_wc_lines.contains(&"import:com.other.Entry"),
        "got: {no_wc_lines:?}"
    );
    assert!(
        !no_wc_lines.contains(&"import:java.io.*"),
        "got: {no_wc_lines:?}"
    );
    assert!(
        no_wc_lines.contains(&"call:java.util.Objects.nonNull"),
        "got: {no_wc_lines:?}"
    );
    assert!(
        no_wc_lines.contains(&"call:com.pkg.Outer.Inner"),
        "got: {no_wc_lines:?}"
    );
    assert!(
        no_wc_lines.contains(&"call:com.pkg.Foo[]"),
        "got: {no_wc_lines:?}"
    );
    let field_wc_lines: Vec<&str> = field_wc.canonical.lines().collect();
    assert!(
        field_wc_lines.contains(&"import:java.nio.charset.*"),
        "got: {field_wc_lines:?}"
    );
    assert!(
        field_wc_lines.contains(&"import:static java.util.Collections.*"),
        "got: {field_wc_lines:?}"
    );
}

#[test]
fn test_go_review_edge_cases_qualified_type_and_non_generic_dispatch() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let go_f = dir.path().join("edge.go");
    fs::write(
        &go_f,
        concat!(
            "package edge\n",
            "import (\n",
            "    Client \"example.com/client\"\n",
            "    \"net/http\"\n",
            ")\n",
            "func Use(c *http.Client, dispatch map[string]func(), fns []func(), i int) {\n",
            "    dispatch[\"create\"]()\n",
            "    fns[i+1]()\n",
            "}\n",
        ),
    )
    .unwrap();

    // Act
    let go_deps = extract_ok(&go_f, "edge.go", Some("Use"), SliceKind::Deps);

    // Assert
    let go_lines: Vec<&str> = go_deps.canonical.lines().collect();
    assert_eq!(go_lines, vec!["import:net/http"]);
}

#[test]
fn test_rust_deeply_chained_generic_function_callees_canonicalize_without_overflow() {
    // Arrange: within-depth Rust chains exceeding MAX_DOT_CHAIN_SEGMENTS (128) while
    // staying <= MAX_AST_DEPTH to exercise bounded wildcard degradation.
    let dir = TempDir::new().unwrap();
    let rs_bounded = dir.path().join("bounded_generic.rs");
    let bounded_calls = format!("foo::<u8>(){}", ".step::<u8>()".repeat(40));
    let bounded_fields = format!(
        "self{}.leaf::<String>()",
        ".inner".repeat(MAX_DOT_CHAIN_SEGMENTS + 10)
    );
    fs::write(
        &rs_bounded,
        format!(
            concat!(
                "use crate::api::foo;\n",
                "use crate::api::bar;\n",
                "struct Runner;\n",
                "impl Runner {{\n",
                "    fn run(&self) {{\n",
                "        {bounded_calls};\n",
                "        {bounded_fields};\n",
                "        self.inner.inner.bounded_leaf::<String>();\n",
                "        bar::<usize>();\n",
                "    }}\n",
                "}}\n",
            ),
            bounded_calls = bounded_calls,
            bounded_fields = bounded_fields,
        ),
    )
    .unwrap();

    // Act
    let deps = extract_ok(
        &rs_bounded,
        "bounded_generic.rs",
        Some("Runner.run"),
        SliceKind::Deps,
    );

    // Assert
    let lines: Vec<&str> = deps.canonical.lines().collect();
    assert!(lines.contains(&"call:crate::api::foo"), "got: {lines:?}");
    assert!(lines.contains(&"call:crate::api::bar"), "got: {lines:?}");
    assert!(lines.contains(&"call:*.step"), "got: {lines:?}");
    assert!(
        lines.contains(&"call:*.leaf"),
        "overlong field chain should degrade cleanly to wildcard receiver; got: {lines:?}"
    );
    assert!(
        lines.contains(&"call:self.inner.inner.bounded_leaf"),
        "bounded self field generic call should stay preserved; got: {lines:?}"
    );
}

#[test]
fn test_rust_over_depth_generic_callees_fail_closed_in_deps_and_stay_bounded_directly() {
    // Arrange: chains exceeding MAX_AST_DEPTH exercise both fail-closed `(deps)` and direct
    // `extract_call_target` depth guards without stack overflow.
    let dir = TempDir::new().unwrap();
    let rs_over = dir.path().join("deep_generic.rs");
    let over_len = MAX_AST_DEPTH + 400;
    let over_calls = format!("foo::<u8>(){}", ".step::<u8>()".repeat(over_len));
    let over_fields = format!("self{}.leaf::<String>()", ".inner".repeat(over_len));
    let over_src = format!(
        "struct Runner;\nimpl Runner {{\n    fn run(&self) {{\n        {over_calls};\n        {over_fields};\n    }}\n}}\n"
    );
    fs::write(&rs_over, &over_src).unwrap();

    // Act
    let over_err = TreeSitterExtractor
        .extract(
            &rs_over,
            "deep_generic.rs",
            Some("Runner.run"),
            SliceKind::Deps,
        )
        .unwrap_err();
    let over_tree = parse_source(LanguageId::Rust, &over_src).unwrap();
    let empty_imports = BTreeMap::new();
    let imports = ImportLookup::new(&empty_imports);
    let mut direct_targets = Vec::new();
    let mut stack = vec![over_tree.root_node()];
    while let Some(node) = stack.pop() {
        if node.kind() == "call_expression" {
            direct_targets.push(extract_call_target(
                LanguageId::Rust,
                node,
                over_src.as_bytes(),
                imports,
            ));
            continue;
        }
        let mut cur = node.walk();
        for child in node.children(&mut cur) {
            stack.push(child);
        }
    }

    // Assert
    assert!(matches!(
        over_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ref detail,
            ..
        } if detail.contains("AST nesting depth exceeds limit")
    ));
    assert!(
        direct_targets.contains(&Some("*.step".to_owned())),
        "got: {direct_targets:?}"
    );
    assert!(
        direct_targets.contains(&Some("*.leaf".to_owned())),
        "got: {direct_targets:?}"
    );
}

#[test]
fn test_cross_language_member_calls_and_java_nested_ctors() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let write = |name: &str, body: &str| {
        let path = dir.path().join(name);
        fs::write(&path, body).unwrap();
        path
    };
    let go_f = write(
        "member.go",
        "package member\nimport nethttp \"net/http\"\nfunc Fetch(req *nethttp.Request) { _, _ = nethttp.DefaultClient.Do(req) }\n",
    );
    let ts_f = write(
        "member.ts",
        "import * as sdk from \"@acme/sdk\";\nexport function send(x: number) { sdk.v2.client.dispatch(x); return Math.floor(x); }\n",
    );
    let js_f = write(
        "member.js",
        "import api from \"./api\";\nexport function invoke() { return api.orders.create(); }\n",
    );
    let java_f = write(
        "NestedCtor.java",
        concat!(
            "package com.example;\n",
            "import com.pkg.Outer;\n",
            "public class NestedCtor {\n",
            "    Object make() {\n",
            "        Object a = new Outer<String>.Inner.Leaf<Integer>();\n",
            "        Object b = new com.raw.Holder.Item();\n",
            "        return a != null ? a : b;\n",
            "    }\n",
            "}\n",
        ),
    );

    // Act
    let go_deps = extract_ok(&go_f, "member.go", Some("Fetch"), SliceKind::Deps);
    let ts_deps = extract_ok(&ts_f, "member.ts", Some("send"), SliceKind::Deps);
    let js_deps = extract_ok(&js_f, "member.js", Some("invoke"), SliceKind::Deps);
    let java_deps = extract_ok(
        &java_f,
        "NestedCtor.java",
        Some("NestedCtor.make"),
        SliceKind::Deps,
    );

    // Assert
    assert_eq!(
        go_deps.canonical,
        "call:net/http.DefaultClient.Do\nimport:net/http"
    );
    assert_eq!(
        ts_deps.canonical,
        "call:@acme/sdk.v2.client.dispatch\ncall:Math.floor\nimport:@acme/sdk"
    );
    assert_eq!(
        js_deps.canonical,
        "call:./api.default.orders.create\nimport:./api.default"
    );
    assert_eq!(
        java_deps.canonical,
        "call:com.pkg.Outer.Inner.Leaf\ncall:com.raw.Holder.Item\nimport:com.pkg.Outer"
    );
}

#[test]
fn test_dot_chain_segment_cap_boundary_degrades_to_wildcard() {
    // Arrange: exact MAX_DOT_CHAIN_SEGMENTS vs MAX_DOT_CHAIN_SEGMENTS + 1 receiver chains.
    let dir = TempDir::new().unwrap();
    let py_f = dir.path().join("cap.py");
    let at_cap = format!("self{}.ok()", ".a".repeat(MAX_DOT_CHAIN_SEGMENTS - 1));
    let over_cap = format!("self{}.degraded()", ".a".repeat(MAX_DOT_CHAIN_SEGMENTS));
    fs::write(
        &py_f,
        format!("class C:\n    def run(self):\n        {at_cap}\n        {over_cap}\n"),
    )
    .unwrap();

    // Act
    let deps = extract_ok(&py_f, "cap.py", Some("C.run"), SliceKind::Deps);

    // Assert
    let expected_at_cap = format!("call:self{}.ok", ".a".repeat(MAX_DOT_CHAIN_SEGMENTS - 1));
    let lines: Vec<&str> = deps.canonical.lines().collect();
    assert_eq!(lines, vec!["call:*.degraded", expected_at_cap.as_str()]);
}

#[test]
fn test_rust_scoped_and_java_type_callees_strip_whitespace_newlines_and_comments() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let rs_f = dir.path().join("scoped.rs");
    let java_f = dir.path().join("Comments.java");
    fs::write(
        &rs_f,
        concat!(
            "use std::collections::HashMap as Map;\n",
            "pub fn run() {\n",
            "    let _ = Map :: new();\n",
            "    let _ = Map\n        ::with_capacity(4);\n",
            "    let _ = Map /* c */ :: /* d */ from([(1, 2)]);\n",
            "    let _ = Map::<String, usize>::default();\n",
            "    let _ = ::Map /* root */ :: abs_only();\n",
            "}\n",
        ),
    )
    .unwrap();
    fs::write(
        &java_f,
        concat!(
            "package com.example;\n",
            "import com.wild.*;\n",
            "import com.pkg.Outer;\n",
            "import com.pkg.Foo;\n",
            "public class Comments {\n",
            "    Object build() {\n",
            "        Object a = new java.util /* c */ .ArrayList<>();\n",
            "        Object b = new Outer<String> /* c */ .Inner<Integer>();\n",
            "        java.util.function.IntFunction<Foo[]> c = Foo /* [] */ [] :: new;\n",
            "        Runnable d = /* lead */ UnknownOuter /* mid */ .Inner::make;\n",
            "        return a != null ? a : (b != null ? b : (c != null ? c : d));\n",
            "    }\n",
            "}\n",
        ),
    )
    .unwrap();

    // Act
    let rs_deps = extract_ok(&rs_f, "scoped.rs", Some("run"), SliceKind::Deps);
    let java_deps = extract_ok(
        &java_f,
        "Comments.java",
        Some("Comments.build"),
        SliceKind::Deps,
    );

    // Assert: Rust aliased scoped calls canonicalize identically without whitespace/comments,
    // while root-qualified `::Map::abs_only()` does not expand the local `Map` alias.
    let rs_lines: Vec<&str> = rs_deps.canonical.lines().collect();
    assert!(
        rs_lines.contains(&"call:std::collections::HashMap::new"),
        "got: {rs_lines:?}"
    );
    assert!(
        rs_lines.contains(&"call:std::collections::HashMap::with_capacity"),
        "got: {rs_lines:?}"
    );
    assert!(
        rs_lines.contains(&"call:std::collections::HashMap::from"),
        "got: {rs_lines:?}"
    );
    assert!(
        rs_lines.contains(&"call:std::collections::HashMap::default"),
        "got: {rs_lines:?}"
    );
    assert!(
        rs_lines.contains(&"call:::Map::abs_only"),
        "got: {rs_lines:?}"
    );
    assert!(
        !rs_lines.iter().any(|l| l.contains("/*") || l.contains(' ')),
        "comment or whitespace leaked into Rust deps: {rs_lines:?}"
    );

    // Assert: Java constructors, array-ctors, method refs, and wildcard detection ignore comments.
    let java_lines: Vec<&str> = java_deps.canonical.lines().collect();
    assert!(
        java_lines.contains(&"call:java.util.ArrayList"),
        "got: {java_lines:?}"
    );
    assert!(
        java_lines.contains(&"call:com.pkg.Outer.Inner"),
        "got: {java_lines:?}"
    );
    assert!(
        java_lines.contains(&"call:com.pkg.Foo[]"),
        "got: {java_lines:?}"
    );
    assert!(
        java_lines.contains(&"call:UnknownOuter.Inner.make"),
        "got: {java_lines:?}"
    );
    assert!(
        java_lines.contains(&"import:com.wild.*"),
        "unresolved commented scoped type should retain wildcard import: {java_lines:?}"
    );
    assert!(
        !java_lines
            .iter()
            .any(|l| l.contains("/*") || l.contains(' ')),
        "comment or whitespace leaked into Java deps: {java_lines:?}"
    );
}

#[test]
fn test_java_type_annotated_array_ctor_method_references_preserved_in_deps() {
    // Arrange: JLS §15.13 type-use annotations wrapping `array_type` in constructor method refs
    let dir = TempDir::new().unwrap();
    let java_f = dir.path().join("AnnotatedArrays.java");
    fs::write(
        &java_f,
        concat!(
            "package com.example;\n",
            "import java.util.function.IntFunction;\n",
            "import com.wild.*;\n",
            "import com.pkg.Foo;\n",
            "import com.pkg.Matrix;\n",
            "public class AnnotatedArrays {\n",
            "    Object make() {\n",
            "        IntFunction<Object> a = @NonNull Foo[]::new;\n",
            "        IntFunction<Object> b = @NonNull Matrix @A [] @B []::new;\n",
            "        IntFunction<Object> c = @NonNull UnknownWild[]::new;\n",
            "        return a != null ? a : (b != null ? b : c);\n",
            "    }\n",
            "}\n",
        ),
    )
    .unwrap();

    // Act
    let deps = extract_ok(
        &java_f,
        "AnnotatedArrays.java",
        Some("AnnotatedArrays.make"),
        SliceKind::Deps,
    );

    // Assert
    let lines: Vec<&str> = deps.canonical.lines().collect();
    assert!(lines.contains(&"call:com.pkg.Foo[]"), "got: {lines:?}");
    assert!(lines.contains(&"call:com.pkg.Matrix[][]"), "got: {lines:?}");
    assert!(lines.contains(&"call:UnknownWild[]"), "got: {lines:?}");
    assert!(
        lines.contains(&"import:com.wild.*"),
        "unresolved annotated array ctor should retain wildcard import: {lines:?}"
    );
}

#[test]
fn test_java_package_qualified_static_calls_and_method_refs_preserve_package_path() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let v1 = dir.path().join("V1.java");
    let v2 = dir.path().join("V2.java");
    let no_eq = dir.path().join("NoEq.java");
    let local_caps = dir.path().join("LocalCaps.java");
    fs::write(
        &v1,
        concat!(
            "class A {\n",
            "    boolean check(Object a, Object b) {\n",
            "        return com.v1.Security.verify(a) && java.util.Objects.equals(a, b);\n",
            "    }\n",
            "    Object ref() { return (java.util.function.Predicate<Object>) com.v1.Checks::isValid; }\n",
            "}\n",
        ),
    )
    .unwrap();
    fs::write(
        &v2,
        concat!(
            "class A {\n",
            "    boolean check(Object a, Object b) {\n",
            "        return com.v2.Security.verify(a) && java.util.Objects.equals(a, b);\n",
            "    }\n",
            "    Object ref() { return (java.util.function.Predicate<Object>) com.v2.Checks::isValid; }\n",
            "}\n",
        ),
    )
    .unwrap();
    fs::write(
        &no_eq,
        "class A { boolean check(Object a, Object b) { return com.v1.Security.verify(a); } }\n",
    )
    .unwrap();
    fs::write(
        &local_caps,
        "class A { void run(Holder localVar) { localVar.ALL_CAPS.foo(); java.io.IO.println(); } }\n",
    )
    .unwrap();

    // Act
    let v1_check = extract_ok(&v1, "V1.java", Some("A.check"), SliceKind::Deps);
    let v2_check = extract_ok(&v2, "V2.java", Some("A.check"), SliceKind::Deps);
    let no_eq_check = extract_ok(&no_eq, "NoEq.java", Some("A.check"), SliceKind::Deps);
    let v1_ref = extract_ok(&v1, "V1.java", Some("A.ref"), SliceKind::Deps);
    let v2_ref = extract_ok(&v2, "V2.java", Some("A.ref"), SliceKind::Deps);
    let caps_deps = extract_ok(
        &local_caps,
        "LocalCaps.java",
        Some("A.run"),
        SliceKind::Deps,
    );

    // Assert
    assert_eq!(
        v1_check.canonical,
        "call:com.v1.Security.verify\ncall:java.util.Objects.equals"
    );
    assert_ne!(v1_check.sig, v2_check.sig);
    assert_ne!(v1_check.sig, no_eq_check.sig);
    assert_eq!(v1_ref.canonical, "call:com.v1.Checks.isValid");
    assert_ne!(v1_ref.sig, v2_ref.sig);
    assert_eq!(caps_deps.canonical, "call:*.foo\ncall:java.io.IO.println");
}

#[test]
fn test_rust_root_scoped_callees_preserve_leading_colons() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let root_f = dir.path().join("root.rs");
    let rel_f = dir.path().join("rel.rs");
    let use_f = dir.path().join("use_root.rs");
    fs::write(&root_f, "pub fn f() { ::foo::bar::run(); }\n").unwrap();
    fs::write(&rel_f, "pub fn f() { foo::bar::run(); }\n").unwrap();
    fs::write(&use_f, "use ::foo::bar;\npub fn f() { bar::run(); }\n").unwrap();

    // Act
    let root_deps = extract_ok(&root_f, "root.rs", Some("f"), SliceKind::Deps);
    let rel_deps = extract_ok(&rel_f, "rel.rs", Some("f"), SliceKind::Deps);
    let use_deps = extract_ok(&use_f, "use_root.rs", Some("f"), SliceKind::Deps);

    // Assert
    assert_eq!(root_deps.canonical, "call:::foo::bar::run");
    assert_eq!(rel_deps.canonical, "call:foo::bar::run");
    assert_ne!(root_deps.sig, rel_deps.sig);
    assert!(use_deps.canonical.contains("call:::foo::bar::run"));
}

#[test]
fn test_rust_ufcs_and_qualified_path_calls_recorded_in_deps() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let rs_f = dir.path().join("ufcs.rs");
    fs::write(
        &rs_f,
        concat!(
            "use crate::m::{Foo, Bar, Outer};\n",
            "pub fn trait_ufcs(x: Foo) { <Foo as Bar>::do_work(&x); }\n",
            "pub fn inherent_ufcs() { <Foo>::build(); }\n",
            "pub fn std_ufcs(v: Vec<u8>) { <Vec<u8> as IntoIterator>::into_iter(v); }\n",
            "pub fn turbo_root_ufcs(x: Foo) { <Foo as ::ext::Trait<u8>>::run::<i32>(&x); }\n",
            "pub fn nested_assoc() { <<Foo as Outer>::Inner>::make(); }\n",
            "pub fn slice_and_dyn(xs: &mut [u8], b: &dyn Bar) {\n",
            "    <[u8]>::sort(xs);\n",
            "    <dyn Bar>::dyn_call(b);\n",
            "}\n",
        ),
    )
    .unwrap();

    // Act & Assert
    assert_eq!(
        extract_ok(&rs_f, "ufcs.rs", Some("trait_ufcs"), SliceKind::Deps).canonical,
        "call:crate::m::Bar::do_work\nimport:crate::m::Bar\nimport:crate::m::Foo"
    );
    assert_eq!(
        extract_ok(&rs_f, "ufcs.rs", Some("inherent_ufcs"), SliceKind::Deps).canonical,
        "call:crate::m::Foo::build\nimport:crate::m::Foo"
    );
    assert_eq!(
        extract_ok(&rs_f, "ufcs.rs", Some("std_ufcs"), SliceKind::Deps).canonical,
        "call:IntoIterator::into_iter"
    );
    assert_eq!(
        extract_ok(&rs_f, "ufcs.rs", Some("turbo_root_ufcs"), SliceKind::Deps).canonical,
        "call:::ext::Trait::run\nimport:crate::m::Foo"
    );
    assert_eq!(
        extract_ok(&rs_f, "ufcs.rs", Some("nested_assoc"), SliceKind::Deps).canonical,
        "call:crate::m::Outer::Inner::make\nimport:crate::m::Foo\nimport:crate::m::Outer"
    );
    assert_eq!(
        extract_ok(&rs_f, "ufcs.rs", Some("slice_and_dyn"), SliceKind::Deps).canonical,
        "call:*::sort\ncall:crate::m::Bar::dyn_call\nimport:crate::m::Bar"
    );
}

#[test]
fn test_js_ts_shadowed_builtin_receiver_and_non_null_or_paren_callee_wrappers() {
    // Arrange (Pass 37 #34)
    let dir = TempDir::new().unwrap();
    let ts_f = dir.path().join("callees.ts");
    fs::write(
        &ts_f,
        concat!(
            "import { cb } from './mod';\n",
            "export function shadowedBuiltin(Math: any, Object: any) {\n",
            "    return [Math.min(1, 2), Object.keys({})];\n",
            "}\n",
            "export function wrappedCallee() {\n",
            "    return [cb!(), (cb)()];\n",
            "}\n",
        ),
    )
    .unwrap();

    // Act
    let shadowed = extract_ok(
        &ts_f,
        "callees.ts",
        Some("shadowedBuiltin"),
        SliceKind::Deps,
    );
    let wrapped = extract_ok(&ts_f, "callees.ts", Some("wrappedCallee"), SliceKind::Deps);

    // Assert
    assert_eq!(shadowed.canonical, "call:*.keys\ncall:*.min");
    assert_eq!(wrapped.canonical, "call:./mod.cb\nimport:./mod.cb");
}

#[test]
fn test_callees_pass43_ts_instantiation_expression_parenthesized_call() {
    let dir = TempDir::new().unwrap();
    let ts_src = r#"
import { fn, ns } from "./mod";
import type { Box } from "./types";

export function callWrapped(): void {
    (fn<string>)(1);
    (ns.fn<Box>)(2);
}
"#;
    let file = dir.path().join("a.ts");
    fs::write(&file, ts_src).unwrap();
    let ev = extract_ok(&file, "a.ts", Some("callWrapped"), SliceKind::Deps);
    assert_eq!(
        ev.canonical,
        "call:./mod.fn\ncall:./mod.ns.fn\nimport:./mod.fn\nimport:./mod.ns\nimport:./types.Box"
    );
}

#[test]
fn test_go_pass42_parenthesized_generic_type_arg_calls_preserve_call_and_reject_indexed_values() {
    // Arrange (Pass 42 #31): `Gen2[(int)](1, 2)`, `Gen0[(int)]()`, nested parens `(((*pkg.T)))`
    // emit `call:`, while parenthesized non-type index dispatches `handlers[(0)]()` stay rejected.
    let dir = TempDir::new().unwrap();
    let go_f = dir.path().join("paren_gen.go");
    fs::write(
        &go_f,
        concat!(
            "package p\n",
            "import pkg \"example.com/pkg\"\n",
            "func Gen2[T any](x, y T) T { return x }\n",
            "func Gen0[T any]() T { var z T; return z }\n",
            "func ParenGenericCalls(handlers []func(), dispatch map[string]func(), i int) int {\n",
            "    _ = Gen0[(int)]()\n",
            "    _ = pkg.Make[(((*pkg.Item)))](1, 2)\n",
            "    handlers[(0)]()\n",
            "    dispatch[(\"k\")]()\n",
            "    handlers[(i + 1)]()\n",
            "    return Gen2[(int)](1, 2)\n",
            "}\n",
        ),
    )
    .unwrap();

    // Act
    let deps = extract_ok(
        &go_f,
        "paren_gen.go",
        Some("ParenGenericCalls"),
        SliceKind::Deps,
    );

    // Assert
    let lines: Vec<&str> = deps.canonical.lines().collect();
    assert!(lines.contains(&"call:Gen2"), "got: {lines:?}");
    assert!(lines.contains(&"call:Gen0"), "got: {lines:?}");
    assert!(
        lines.contains(&"call:example.com/pkg.Make"),
        "got: {lines:?}"
    );
    assert!(lines.contains(&"import:example.com/pkg"), "got: {lines:?}");
    assert!(
        !lines
            .iter()
            .any(|l| l.contains("handlers") || l.contains("dispatch")),
        "parenthesized non-type index dispatch should not emit call: {lines:?}"
    );
}

#[test]
fn test_go_pass43_parenthesized_generic_calls_preserve_call_targets() {
    // Arrange (Pass 43 #16)
    let dir = TempDir::new().unwrap();
    let go_f = dir.path().join("paren_callee.go");
    fs::write(
        &go_f,
        concat!(
            "package p\n",
            "import pkg2 \"example.com/testmod/pkg2\"\n",
            "func Gen2[T, U any](a T, b U) T { return a }\n",
            "func Gen0[T any]() T { var z T; return z }\n",
            "func Run(handlers []func(), dispatch map[string]func(), o Opt) {\n",
            "    _ = (pkg2.Gen[int])(1)\n",
            "    _ = (pkg2.Gen[int, string])(1, \"a\")\n",
            "    _ = ((pkg2.Gen[int]))(1)\n",
            "    _ = (pkg2.Gen)[int](1)\n",
            "    _ = (pkg2.Gen[*pkg2.Item])(1)\n",
            "    _ = (o.Some[int])(1)\n",
            "    _ = (o.Some[int, string])(1, \"a\")\n",
            "    _ = (Gen2[int, string])(1, \"a\")\n",
            "    _ = (Gen0[int])()\n",
            "    (handlers[0])()\n",
            "    (handlers[(0)])()\n",
            "    (dispatch[\"k\"])()\n",
            "    _ = (int)(1)\n",
            "    _ = ([]byte)(\"hi\")\n",
            "}\n",
        ),
    )
    .unwrap();

    // Act
    let deps = extract_ok(&go_f, "paren_callee.go", Some("Run"), SliceKind::Deps);

    // Assert
    let lines: Vec<&str> = deps.canonical.lines().collect();
    assert!(
        lines.contains(&"call:example.com/testmod/pkg2.Gen"),
        "got: {lines:?}"
    );
    assert!(lines.contains(&"call:Gen2"), "got: {lines:?}");
    assert!(lines.contains(&"call:Gen0"), "got: {lines:?}");
    assert!(lines.contains(&"call:*.Some"), "got: {lines:?}");
    assert!(
        lines.contains(&"import:example.com/testmod/pkg2"),
        "got: {lines:?}"
    );
    assert!(
        !lines.iter().any(|l| l.contains("handlers")
            || l.contains("dispatch")
            || l.contains("int")
            || l.contains("byte")),
        "unexpected non-call target emitted: {lines:?}"
    );
}

#[test]
fn test_rust_pass45_l53_parenthesized_callees_preserve_call_targets() {
    // Arrange (#53)
    let dir = TempDir::new().unwrap();
    let rs_f = dir.path().join("paren_callee.rs");
    fs::write(
        &rs_f,
        concat!(
            "use dep::helper;\n",
            "use dep::gen_helper;\n",
            "pub struct S { pub cb: fn() }\n",
            "impl S {\n",
            "    pub fn run(&self) {\n",
            "        (self.cb)();\n",
            "        (helper)();\n",
            "        ((helper))();\n",
            "        (gen_helper::<u8>)();\n",
            "    }\n",
            "}\n",
        ),
    )
    .unwrap();

    // Act
    let deps = extract_ok(&rs_f, "paren_callee.rs", Some("S.run"), SliceKind::Deps);

    // Assert
    let lines: Vec<&str> = deps.canonical.lines().collect();
    assert!(lines.contains(&"call:self.cb"), "got: {lines:?}");
    assert!(lines.contains(&"call:dep::helper"), "got: {lines:?}");
    assert!(lines.contains(&"call:dep::gen_helper"), "got: {lines:?}");
    assert!(lines.contains(&"import:dep::helper"), "got: {lines:?}");
    assert!(lines.contains(&"import:dep::gen_helper"), "got: {lines:?}");
}

#[test]
fn test_callees_pass45_ts_root_shadowed_builtin_receivers_not_dropped() {
    let dir = TempDir::new().unwrap();
    let ts_f = dir.path().join("root_shadowed_builtin.ts");
    fs::write(
        &ts_f,
        concat!(
            "const Math = { min: (a: number, b: number) => a + b };\n",
            "const Object = { keys: (_x: object) => [] };\n",
            "const parseInt = () => 1;\n",
            "export function useShadowedBuiltins(): number {\n",
            "    Object.keys({});\n",
            "    return Math.min(1, 2) + parseInt();\n",
            "}\n",
        ),
    )
    .unwrap();

    let ev = extract_ok(
        &ts_f,
        "root_shadowed_builtin.ts",
        Some("useShadowedBuiltins"),
        SliceKind::Deps,
    );
    assert_eq!(ev.canonical, "call:*.keys\ncall:*.min\ncall:parseInt");
}
