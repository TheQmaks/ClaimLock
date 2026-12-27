use std::fs;

use tempfile::TempDir;

use crate::errors::ClaimLockError;
use crate::extractors::languages::MAX_AST_DEPTH;
use crate::extractors::treesitter::tests::{TreeSitterExtractor, extract_ok};
use crate::models::{IssueKind, SliceKind};

#[test]
fn test_python_dotted_import_alias_invariance_in_deps() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let py_a = dir.path().join("a.py");
    let py_b = dir.path().join("b.py");
    fs::write(
        &py_a,
        "import urllib.request\n\ndef fetch(url: str):\n    return urllib.request.urlopen(url)\n",
    )
    .unwrap();
    fs::write(
        &py_b,
        "import urllib.request as req\n\ndef fetch(url: str):\n    return req.urlopen(url)\n",
    )
    .unwrap();

    // Act
    let deps_a = extract_ok(&py_a, "a.py", Some("fetch"), SliceKind::Deps);
    let deps_b = extract_ok(&py_b, "b.py", Some("fetch"), SliceKind::Deps);

    // Assert
    assert_eq!(deps_a.canonical, deps_b.canonical);
    assert_eq!(
        deps_a.canonical,
        "call:urllib.request.urlopen\nimport:urllib.request"
    );
}

#[test]
fn test_go_v2_deps_rust_macros_and_java_record_compact_constructor() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let go_f = dir.path().join("db.go");
    let rs_f = dir.path().join("log.rs");
    let java_f = dir.path().join("Money.java");

    fs::write(
        &go_f,
        concat!(
            "package db\n",
            "import \"github.com/jackc/pgx/v5\"\n",
            "func Open(dsn string) {\n",
            "    pgx.Connect(dsn)\n",
            "}\n",
        ),
    )
    .unwrap();
    fs::write(
        &rs_f,
        concat!(
            "use tracing::info;\n",
            "pub fn emit() {\n",
            "    info!(\"started\");\n",
            "}\n",
        ),
    )
    .unwrap();
    fs::write(
        &java_f,
        concat!(
            "public record Money(int cents) {\n",
            "    public Money {\n",
            "        if (cents < 0) throw new IllegalArgumentException();\n",
            "    }\n",
            "}\n",
        ),
    )
    .unwrap();

    // Act
    let go_deps = extract_ok(&go_f, "db.go", Some("Open"), SliceKind::Deps);
    let rs_deps = extract_ok(&rs_f, "log.rs", Some("emit"), SliceKind::Deps);
    let java_ctor = extract_ok(
        &java_f,
        "Money.java",
        Some("Money.Money"),
        SliceKind::Signature,
    );

    // Assert
    assert_eq!(
        go_deps.canonical,
        "call:github.com/jackc/pgx/v5.Connect\nimport:github.com/jackc/pgx/v5"
    );
    assert_eq!(
        rs_deps.canonical,
        "call:tracing::info!\nimport:tracing::info"
    );
    assert!(
        !java_ctor
            .snapshot
            .as_deref()
            .unwrap()
            .contains("IllegalArgumentException")
    );
}

#[test]
fn test_java_deps_method_refs_static_receivers_and_wildcard_imports() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let svc_f = dir.path().join("Service.java");
    fs::write(
        &svc_f,
        concat!(
            "package com.example;\n",
            "import java.io.*;\n",
            "import java.util.ArrayList;\n",
            "import java.util.Objects;\n",
            "import java.util.List;\n",
            "public class Service {\n",
            "    void helper(Object o) {}\n",
            "    void run(Reader r, List<String> list) throws Exception {\n",
            "        Class.forName(\"java.lang.String\");\n",
            "        UnsafeAllocator.INSTANCE.newInstance(String.class);\n",
            "        list.stream().filter(Objects::nonNull).map(ArrayList::new).forEach(this::helper);\n",
            "        list.add(\"ok\");\n",
            "    }\n",
            "    void pureLocal(String s) {\n",
            "        new ArrayList<String>().add(s);\n",
            "    }\n",
            "}\n",
        ),
    )
    .unwrap();

    // Act
    let run_deps = extract_ok(&svc_f, "Service.java", Some("Service.run"), SliceKind::Deps);
    let pure_deps = extract_ok(
        &svc_f,
        "Service.java",
        Some("Service.pureLocal"),
        SliceKind::Deps,
    );

    // Assert
    let run_lines: Vec<&str> = run_deps.canonical.lines().collect();
    assert!(
        run_lines.contains(&"call:Class.forName"),
        "got: {run_lines:?}"
    );
    assert!(
        run_lines.contains(&"call:UnsafeAllocator.INSTANCE.newInstance"),
        "got: {run_lines:?}"
    );
    assert!(
        run_lines.contains(&"call:java.util.Objects.nonNull"),
        "got: {run_lines:?}"
    );
    assert!(
        run_lines.contains(&"call:java.util.ArrayList"),
        "got: {run_lines:?}"
    );
    assert!(
        run_lines.contains(&"call:this.helper"),
        "got: {run_lines:?}"
    );
    assert!(
        run_lines.contains(&"call:*.add")
            && !run_lines.contains(&"call:*.stream")
            && !run_lines.contains(&"call:*.filter")
            && !run_lines.contains(&"call:*.map"),
        "Java stream/filter/map noise should be filtered while domain verb add is kept; got: {run_lines:?}"
    );
    assert!(
        run_lines.contains(&"import:java.io.*"),
        "got: {run_lines:?}"
    );
    let pure_lines: Vec<&str> = pure_deps.canonical.lines().collect();
    assert!(
        !pure_lines.contains(&"import:java.io.*"),
        "got: {pure_lines:?}"
    );
}

#[test]
fn test_deep_python_dot_chains_complete_linearly_within_depth_and_fail_closed_past_limit() {
    // Arrange: within-depth (200-segment) and over-depth (4,000-segment) Python dot-chains.
    let dir = TempDir::new().unwrap();
    let py_single = dir.path().join("deep_single.py");
    let py_dotted = dir.path().join("deep_dotted.py");
    let py_over = dir.path().join("over_depth.py");
    let tail_200 = ".a".repeat(200);
    let tail_4000 = ".a".repeat(4_000);

    fs::write(
        &py_single,
        format!("import a\n\ndef f():\n    return a{tail_200}.g()\n"),
    )
    .unwrap();
    fs::write(
        &py_dotted,
        format!("import a.b\n\ndef f():\n    return a.b{tail_200}.g()\n"),
    )
    .unwrap();
    fs::write(
        &py_over,
        format!("import a\n\ndef f():\n    return a{tail_4000}.g()\n"),
    )
    .unwrap();

    // Act
    let py_single_deps = extract_ok(&py_single, "deep_single.py", Some("f"), SliceKind::Deps);
    let py_dotted_deps = extract_ok(&py_dotted, "deep_dotted.py", Some("f"), SliceKind::Deps);
    let over_err = TreeSitterExtractor
        .extract(&py_over, "over_depth.py", Some("f"), SliceKind::Deps)
        .unwrap_err();

    // Assert
    assert_eq!(py_single_deps.canonical, "call:*.g\nimport:a");
    assert_eq!(py_dotted_deps.canonical, "call:*.g\nimport:a.b");
    assert!(matches!(
        over_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ref detail,
            ..
        } if detail.contains("AST nesting depth exceeds limit")
    ));
}

#[test]
fn test_deps_fails_closed_above_max_ast_depth_matching_body_and_signature() {
    // Arrange: deeply nested Python expression and Java method exceeding MAX_AST_DEPTH
    let dir = TempDir::new().unwrap();
    let py_f = dir.path().join("nested.py");
    let java_f = dir.path().join("Nested.java");
    let depth = MAX_AST_DEPTH + 44;
    let parens = format!("{}1{}", "(".repeat(depth), ")".repeat(depth));
    fs::write(
        &py_f,
        format!("import os\n\ndef deep():\n    return {parens}\n"),
    )
    .unwrap();
    fs::write(
        &java_f,
        format!(
            "import foo.*;\npublic class Nested {{\n    int deep() {{ return {parens}; }}\n}}\n"
        ),
    )
    .unwrap();

    // Act
    let py_deps = TreeSitterExtractor
        .extract(&py_f, "nested.py", Some("deep"), SliceKind::Deps)
        .unwrap_err();
    let py_body = TreeSitterExtractor
        .extract(&py_f, "nested.py", Some("deep"), SliceKind::Body)
        .unwrap_err();
    let java_deps = TreeSitterExtractor
        .extract(&java_f, "Nested.java", Some("Nested.deep"), SliceKind::Deps)
        .unwrap_err();

    // Assert
    for err in [py_deps, py_body, java_deps] {
        assert!(matches!(
            err,
            ClaimLockError::TargetResolution {
                kind: IssueKind::Broken,
                ref detail,
                ..
            } if detail.contains("AST nesting depth exceeds limit")
        ));
    }
}

#[test]
fn test_python_longest_prefix_import_resolution_preserves_exact_semantics() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let py_f = dir.path().join("longest.py");
    fs::write(
        &py_f,
        concat!(
            "import a\n",
            "import a.b\n",
            "import a.b.c as abc\n",
            "\n",
            "def only_ab():\n",
            "    return a.b.run()\n",
            "\n",
            "def only_a():\n",
            "    return a.other.run()\n",
            "\n",
            "def mixed():\n",
            "    a.b.run()\n",
            "    a.other.run()\n",
            "    abc.deep()\n",
        ),
    )
    .unwrap();

    // Act
    let nested_deps = extract_ok(&py_f, "longest.py", Some("only_ab"), SliceKind::Deps);
    let root_deps = extract_ok(&py_f, "longest.py", Some("only_a"), SliceKind::Deps);
    let mixed_deps = extract_ok(&py_f, "longest.py", Some("mixed"), SliceKind::Deps);

    // Assert
    assert_eq!(nested_deps.canonical, "call:a.b.run\nimport:a.b");
    assert_eq!(root_deps.canonical, "call:a.other.run\nimport:a");
    assert_eq!(
        mixed_deps.canonical,
        "call:a.b.c.deep\ncall:a.b.run\ncall:a.other.run\nimport:a\nimport:a.b\nimport:a.b.c"
    );
}

#[test]
fn test_go_const_continuations_extract_inherited_type_and_value_deps() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let go_f = dir.path().join("consts.go");
    fs::write(
        &go_f,
        concat!(
            "package cfg\n",
            "import (\n",
            "    \"fmt\"\n",
            "    \"time\"\n",
            ")\n",
            "const (\n",
            "    A time.Duration = iota\n",
            "    B\n",
            "    Reset = 10\n",
            "    AfterReset\n",
            ")\n",
            "const (\n",
            "    First = fmt.Sprint(iota)\n",
            "    Second\n",
            ")\n",
        ),
    )
    .unwrap();

    // Act
    let deps_a = extract_ok(&go_f, "consts.go", Some("A"), SliceKind::Deps);
    let deps_b = extract_ok(&go_f, "consts.go", Some("B"), SliceKind::Deps);
    let deps_after_reset = extract_ok(&go_f, "consts.go", Some("AfterReset"), SliceKind::Deps);
    let deps_first = extract_ok(&go_f, "consts.go", Some("First"), SliceKind::Deps);
    let deps_second = extract_ok(&go_f, "consts.go", Some("Second"), SliceKind::Deps);

    // Assert
    assert_eq!(deps_a.canonical, "import:time");
    assert_eq!(deps_b.canonical, deps_a.canonical);
    assert_eq!(deps_after_reset.canonical, "");
    assert_eq!(deps_first.canonical, "call:fmt.Sprint\nimport:fmt");
    assert_eq!(deps_second.canonical, deps_first.canonical);
}

#[test]
fn test_js_ts_tsx_object_shorthand_properties_record_import_deps_without_destructuring_fp() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let body = concat!(
        "import { helper } from \"./v1\";\n",
        "export function objLit() { return { helper }; }\n",
        "export function destructure(o) { const { helper } = o; return 1; }\n",
        "export function paramDestructure({ helper }) { return 1; }\n",
        "export function pairKey(localVal) { return { helper: localVal }; }\n",
    );
    let ts_body = concat!(
        "import { helper } from \"./v1\";\n",
        "export function objLit() { return { helper }; }\n",
        "export function destructure(o: { helper: number }) { const { helper } = o; return 1; }\n",
        "export function paramDestructure({ helper }: { helper: number }) { return 1; }\n",
        "export function pairKey(localVal: number) { return { helper: localVal }; }\n",
    );

    // Act & Assert across JS, TS, and TSX
    for (name, src) in [
        ("shorthand.js", body),
        ("shorthand.ts", ts_body),
        ("shorthand.tsx", ts_body),
    ] {
        let path = dir.path().join(name);
        fs::write(&path, src).unwrap();

        let obj_deps = extract_ok(&path, name, Some("objLit"), SliceKind::Deps);
        let destr_deps = extract_ok(&path, name, Some("destructure"), SliceKind::Deps);
        let param_deps = extract_ok(&path, name, Some("paramDestructure"), SliceKind::Deps);
        let pair_deps = extract_ok(&path, name, Some("pairKey"), SliceKind::Deps);

        assert_eq!(obj_deps.canonical, "import:./v1.helper", "file {name}");
        assert_eq!(destr_deps.canonical, "", "file {name}");
        assert_eq!(param_deps.canonical, "", "file {name}");
        assert_eq!(pair_deps.canonical, "", "file {name}");
    }
}

#[test]
fn test_rust_deps_canonicalizes_self_alias_and_root_scoped_use_lists() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let self_f = dir.path().join("self_alias.rs");
    let root_plain = dir.path().join("root_plain.rs");
    let root_list = dir.path().join("root_list.rs");
    fs::write(&self_f, "use self as s;\npub fn f() { s::m::hi(); }\n").unwrap();
    fs::write(
        &root_plain,
        "use ::std;\npub fn f() { let _ = std::env::args(); }\n",
    )
    .unwrap();
    fs::write(
        &root_list,
        "use ::{std};\npub fn f() { let _ = std::env::args(); }\n",
    )
    .unwrap();

    // Act
    let self_deps = extract_ok(&self_f, "self_alias.rs", Some("f"), SliceKind::Deps);
    let plain_deps = extract_ok(&root_plain, "root_plain.rs", Some("f"), SliceKind::Deps);
    let list_deps = extract_ok(&root_list, "root_list.rs", Some("f"), SliceKind::Deps);

    // Assert
    assert_eq!(self_deps.canonical, "call:self::m::hi\nimport:self");
    assert_eq!(plain_deps.canonical, list_deps.canonical);
    assert_eq!(plain_deps.canonical, "call:::std::env::args\nimport:::std");
}

#[test]
fn test_java_method_reference_rhs_does_not_trigger_static_or_wildcard_imports() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let java_f = dir.path().join("A.java");
    fs::write(
        &java_f,
        concat!(
            "import static com.other.Util.println;\n",
            "import static com.other.MathHelpers.*;\n",
            "import java.util.List;\n",
            "class A {\n",
            "    void f(List<String> xs) { xs.forEach(java.lang.System.out::println); }\n",
            "    void g(List<String> xs) { xs.stream().map(java.lang.String::toUpperCase); }\n",
            "    void h(List<String> xs) { xs.forEach(System.out::println); }\n",
            "}\n",
        ),
    )
    .unwrap();

    // Act
    let f_deps = extract_ok(&java_f, "A.java", Some("A.f"), SliceKind::Deps);
    let g_deps = extract_ok(&java_f, "A.java", Some("A.g"), SliceKind::Deps);
    let h_deps = extract_ok(&java_f, "A.java", Some("A.h"), SliceKind::Deps);

    // Assert: RHS `println` / `toUpperCase` never triggers `Util.println`, and package-qualified
    // `java.lang.System.out::println` / `java.lang.String::toUpperCase` do not trigger static
    // wildcards, whereas unqualified `System.out::println` retains `MathHelpers.*` (JLS §6.5.2).
    assert!(!f_deps.canonical.contains("com.other.Util.println"));
    assert!(!f_deps.canonical.contains("com.other.MathHelpers.*"));
    assert!(f_deps.canonical.contains("import:java.util.List"));
    assert!(!g_deps.canonical.contains("com.other.MathHelpers.*"));
    assert!(g_deps.canonical.contains("import:java.util.List"));
    assert!(!h_deps.canonical.contains("com.other.Util.println"));
    assert!(
        h_deps
            .canonical
            .contains("import:static com.other.MathHelpers.*")
    );
}

#[test]
fn test_deps_excludes_non_import_positions_in_ts_and_rust() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let ts_f = dir.path().join("app.ts");
    let rs_f = dir.path().join("lib.rs");
    fs::write(
        &ts_f,
        concat!(
            "import { Request, B, MyIface, MyAlias, MyEnum } from \"./models\";\n",
            "import * as Express from \"express\";\n",
            "import * as A from \"./ns\";\n",
            "export type Handler = (req: Express.Request) => Promise<A.B.Request>;\n",
            "export interface MyIface { x: number }\n",
            "export type MyAlias = string;\n",
            "export enum MyEnum { One = 1 }\n",
        ),
    )
    .unwrap();
    fs::write(
        &rs_f,
        concat!(
            "use other::{ctx, foo, MyType, MY_CONST, MY_STAT, my_mod};\n",
            "pub fn f<'ctx>(x: &'ctx str) -> &'ctx str { 'foo: loop { break 'foo; } x }\n",
            "pub type MyType = u32;\n",
            "pub const MY_CONST: u32 = 1;\n",
            "pub static MY_STAT: u32 = 2;\n",
            "pub mod my_mod {}\n",
        ),
    )
    .unwrap();

    // Act & Assert
    assert_eq!(
        extract_ok(&ts_f, "app.ts", Some("Handler"), SliceKind::Deps).canonical,
        "import:./ns\nimport:express"
    );
    for sel in ["MyIface", "MyAlias", "MyEnum"] {
        assert_eq!(
            extract_ok(&ts_f, "app.ts", Some(sel), SliceKind::Deps).canonical,
            ""
        );
    }
    for sel in ["f", "MyType", "MY_CONST", "MY_STAT", "my_mod"] {
        assert_eq!(
            extract_ok(&rs_f, "lib.rs", Some(sel), SliceKind::Deps).canonical,
            ""
        );
    }
}

#[test]
fn test_deps_excludes_non_import_positions_in_java_and_go() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let java_f = dir.path().join("A.java");
    let go_f = dir.path().join("pkg.go");
    fs::write(
        &java_f,
        concat!(
            "import static com.other.Util.loop;\n",
            "import com.other.Kind;\n",
            "class A { void f() { loop: while (true) { break loop; } } }\n",
            "enum Kind { ONE }\n",
        ),
    )
    .unwrap();
    fs::write(
        &go_f,
        concat!(
            "package p\n",
            "import \"example.com/foo\"\n",
            "type S struct { foo int }\n",
            "func f() S { return S{foo: 1} }\n",
            "type foo = int\n",
            "func real() { foo.Run() }\n",
        ),
    )
    .unwrap();

    // Act & Assert
    for sel in ["A.f", "Kind"] {
        assert_eq!(
            extract_ok(&java_f, "A.java", Some(sel), SliceKind::Deps).canonical,
            ""
        );
    }
    for sel in ["f", "foo"] {
        assert_eq!(
            extract_ok(&go_f, "pkg.go", Some(sel), SliceKind::Deps).canonical,
            ""
        );
    }
    assert_eq!(
        extract_ok(&go_f, "pkg.go", Some("real"), SliceKind::Deps).canonical,
        "call:example.com/foo.Run\nimport:example.com/foo"
    );
}

#[test]
fn test_deps_excludes_variant_param_declarator_type_param_and_preserves_nested_export_quotes() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let rs_f = dir.path().join("decls.rs");
    let java_f = dir.path().join("Decls.java");
    let ts_f = dir.path().join("decls.ts");
    let py_f = dir.path().join("decls.py");
    let reexp_f = dir.path().join("reexp.js");
    fs::write(
        &rs_f,
        concat!(
            "use other::{Foo, foo, T, N, Bound};\n",
            "pub enum E { Foo }\n",
            "pub trait Tr { fn foo(&self); }\n",
            "pub fn f<T, const N: usize>() {}\n",
            "pub fn with_default<T = Bound>() {}\n",
        ),
    )
    .unwrap();
    fs::write(
        &java_f,
        concat!(
            "import static other.X.bar;\n",
            "import com.example.T;\n",
            "class A<T> { public int bar = 1; }\n",
            "record R(int bar) {}\n",
        ),
    )
    .unwrap();
    fs::write(
        &ts_f,
        concat!(
            "import { T, foo } from './m';\n",
            "export function f<T>() {}\n",
            "export const g = function foo() { return 1; };\n",
        ),
    )
    .unwrap();
    fs::write(
        &py_f,
        "from other import Foo, T, Bound\ntype Foo[T] = int\ntype Used = Bound\n",
    )
    .unwrap();
    fs::write(&reexp_f, "export { \"'a'\" as default } from './m';\n").unwrap();

    // Act & Assert
    for sel in ["E", "Tr", "f"] {
        assert_eq!(
            extract_ok(&rs_f, "decls.rs", Some(sel), SliceKind::Deps).canonical,
            ""
        );
    }
    assert_eq!(
        extract_ok(&rs_f, "decls.rs", Some("with_default"), SliceKind::Deps).canonical,
        "import:other::Bound"
    );
    for sel in ["A", "A.bar", "R"] {
        assert_eq!(
            extract_ok(&java_f, "Decls.java", Some(sel), SliceKind::Deps).canonical,
            ""
        );
    }
    for sel in ["f", "g"] {
        assert_eq!(
            extract_ok(&ts_f, "decls.ts", Some(sel), SliceKind::Deps).canonical,
            ""
        );
    }
    assert_eq!(
        extract_ok(&py_f, "decls.py", Some("Foo"), SliceKind::Deps).canonical,
        ""
    );
    assert_eq!(
        extract_ok(&py_f, "decls.py", Some("Used"), SliceKind::Deps).canonical,
        "import:other.Bound"
    );
    assert_eq!(
        extract_ok(&reexp_f, "reexp.js", Some("default"), SliceKind::Deps).canonical,
        "import:./m.'a'"
    );
}

#[test]
fn test_jsx_tsx_lowercase_intrinsic_tags_excluded_while_components_and_members_kept() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let tsx_f = dir.path().join("page.tsx");
    fs::write(
        &tsx_f,
        concat!(
            "import { form, input, button, div, svg, path, Card, Ctx } from \"./ui\";\n",
            "export function Page() {\n",
            "    return <div><form><input /><button>Go</button><Card /><Ctx.Provider /><svg:path /></form></div>;\n",
            "}\n",
        ),
    )
    .unwrap();

    // Act
    let deps = extract_ok(&tsx_f, "page.tsx", Some("Page"), SliceKind::Deps);

    // Assert
    assert_eq!(deps.canonical, "import:./ui.Card\nimport:./ui.Ctx");
}

#[test]
fn test_python_pep695_constrained_splat_type_params_and_keyword_pattern_excluded() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let py_f = dir.path().join("pep695.py");
    fs::write(
        &py_f,
        concat!(
            "from other import T, Bound, Ts, P, x, Point\n",
            "def f[T: Bound]() -> None:\n",
            "    pass\n",
            "class Box[T: Bound]:\n",
            "    pass\n",
            "type Alias[T: Bound] = int\n",
            "def g[*Ts, **P]() -> None:\n",
            "    pass\n",
            "def m(v):\n",
            "    match v:\n",
            "        case Point(x=1):\n",
            "            return 1\n",
        ),
    )
    .unwrap();

    // Act & Assert
    for sel in ["f", "Box", "Alias"] {
        assert_eq!(
            extract_ok(&py_f, "pep695.py", Some(sel), SliceKind::Deps).canonical,
            "import:other.Bound"
        );
    }
    assert_eq!(
        extract_ok(&py_f, "pep695.py", Some("g"), SliceKind::Deps).canonical,
        ""
    );
    assert_eq!(
        extract_ok(&py_f, "pep695.py", Some("m"), SliceKind::Deps).canonical,
        "import:other.Point"
    );
}

#[test]
fn test_deps_excludes_parameter_and_local_bindings_in_py_ts_rust_and_java() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let py_f = dir.path().join("binds.py");
    let ts_f = dir.path().join("binds.ts");
    let rs_f = dir.path().join("binds.rs");
    let java_f = dir.path().join("Binds.java");
    fs::write(
        &py_f,
        concat!(
            "import os, sys\n",
            "def f1(os): return 0\n",
            "def f2(os: int): return 0\n",
            "def f3(os=1): return 0\n",
            "def f4(*os, **sys): return 0\n",
            "def f5(c):\n",
            "    try:\n",
            "        with c as os:\n",
            "            return 0\n",
            "    except Exception as sys:\n",
            "        return 1\n",
        ),
    )
    .unwrap();
    fs::write(
        &ts_f,
        concat!(
            "import { foo, err } from \"./m\";\n",
            "export function f1(foo: number) { return 0; }\n",
            "export function f2(foo?: number) { return 0; }\n",
            "export function f3(...foo: number[]) { return 0; }\n",
            "export type F4 = (foo: number) => void;\n",
            "export function f5() { try { return 1; } catch (err) { return 0; } }\n",
        ),
    )
    .unwrap();
    fs::write(
        &rs_f,
        concat!(
            "use other::bar;\n",
            "pub fn f1(bar: i32) -> i32 { 0 }\n",
            "pub fn f2() -> i32 { let bar = 1; let _ = |bar: i32| 0; 0 }\n",
        ),
    )
    .unwrap();
    fs::write(
        &java_f,
        concat!(
            "import static other.Cfg.r;\n",
            "import static other.Cfg.s;\n",
            "class Binds {\n",
            "    int f(Object o) {\n",
            "        try (String r = \"\") { return 0; }\n",
            "    }\n",
            "    int g(Object o) { return (o instanceof String s) ? 1 : 0; }\n",
            "    int h(Object o) { return switch (o) { case String s -> 1; default -> 0; }; }\n",
            "}\n",
        ),
    )
    .unwrap();

    // Act & Assert
    for (path, name, sels) in [
        (&py_f, "binds.py", &["f1", "f2", "f3", "f4", "f5"][..]),
        (&ts_f, "binds.ts", &["f1", "f2", "f3", "F4", "f5"][..]),
        (&rs_f, "binds.rs", &["f1", "f2"][..]),
        (
            &java_f,
            "Binds.java",
            &["Binds.f", "Binds.g", "Binds.h"][..],
        ),
    ] {
        for &sel in sels {
            assert_eq!(
                extract_ok(path, name, Some(sel), SliceKind::Deps).canonical,
                "",
                "{name}#{sel}"
            );
        }
    }
}

#[test]
fn test_deps_excludes_lambda_destructuring_loop_bindings_but_keeps_refutable_rust_match() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let java_f = dir.path().join("Lambdas.java");
    let ts_f = dir.path().join("destr.ts");
    let py_f = dir.path().join("loops.py");
    let rs_f = dir.path().join("pats.rs");
    fs::write(
        &java_f,
        concat!(
            "import static pkg.Util.x;\n",
            "import static pkg.Util.y;\n",
            "class Lambdas {\n",
            "    void single(java.util.List<Integer> xs) { xs.forEach(x -> {}); }\n",
            "    void pair(java.util.Map<Integer, Integer> m) { m.forEach((x, y) -> {}); }\n",
            "    int rec(Object o) { return (o instanceof Box(int x, int y)) ? 1 : 0; }\n",
            "}\n",
        ),
    )
    .unwrap();
    fs::write(
        &ts_f,
        concat!(
            "import { foo, bar, baz } from './lib';\n",
            "export const arrow = (xs: number[]) => xs.map(foo => 1);\n",
            "export function destr(obj: { k: number }, arr: number[]) {\n",
            "    const { k: bar } = obj;\n",
            "    const [baz] = arr;\n",
            "    for (const foo of arr) { return 1; }\n",
            "    return 0;\n",
            "}\n",
        ),
    )
    .unwrap();
    fs::write(
        &py_f,
        concat!(
            "from other import foo, bar\n",
            "def f(xs):\n",
            "    for foo in xs:\n",
            "        pass\n",
            "    for (foo, bar) in xs:\n",
            "        pass\n",
            "    return [1 for bar in xs]\n",
        ),
    )
    .unwrap();
    fs::write(
        &rs_f,
        concat!(
            "use other::{foo, bar, SENTINEL};\n",
            "pub fn irref(xs: &[i32], pair: (i32, i32)) -> i32 {\n",
            "    for foo in xs {}\n",
            "    let (bar, _) = pair;\n",
            "    1\n",
            "}\n",
            "pub fn refut(v: (i32, i32)) -> i32 {\n",
            "    match v { (SENTINEL, _) => 1, _ => 0 }\n",
            "}\n",
        ),
    )
    .unwrap();

    // Act & Assert
    for sel in ["Lambdas.single", "Lambdas.pair", "Lambdas.rec"] {
        let deps = extract_ok(&java_f, "Lambdas.java", Some(sel), SliceKind::Deps).canonical;
        assert!(!deps.contains("pkg.Util"), "{sel} got: {deps:?}");
    }
    for sel in ["arrow", "destr"] {
        let deps = extract_ok(&ts_f, "destr.ts", Some(sel), SliceKind::Deps).canonical;
        assert!(!deps.contains("import:./lib"), "{sel} got: {deps:?}");
    }
    assert_eq!(
        extract_ok(&py_f, "loops.py", Some("f"), SliceKind::Deps).canonical,
        ""
    );
    assert_eq!(
        extract_ok(&rs_f, "pats.rs", Some("irref"), SliceKind::Deps).canonical,
        ""
    );
    assert_eq!(
        extract_ok(&rs_f, "pats.rs", Some("refut"), SliceKind::Deps).canonical,
        "import:other::SENTINEL"
    );
}

#[test]
fn test_python_with_as_destructuring_and_pep634_match_case_patterns() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let py_f = dir.path().join("match_with.py");
    fs::write(
        &py_f,
        concat!(
            "import pkg\n",
            "import pkg.sub\n",
            "from mod import A, B, C, CONST, Point, arr\n",
            "from other import Sub, Val\n",
            "def with_destr(ctx):\n",
            "    with ctx() as (A, B):\n",
            "        pass\n",
            "    with ctx() as [A, [B, *C]]:\n",
            "        pass\n",
            "def with_sub(ctx):\n",
            "    with ctx() as (A, arr[CONST]):\n",
            "        pass\n",
            "def captures(v):\n",
            "    match v:\n",
            "        case A: return 1\n",
            "        case [A, B]: return 2\n",
            "        case (A, B): return 3\n",
            "        case {\"k\": A}: return 4\n",
            "        case [*A]: return 5\n",
            "        case {**A}: return 6\n",
            "        case [A] | (A,): return 7\n",
            "def class_pat(v):\n",
            "    match v:\n",
            "        case Point(A): return 1\n",
            "        case Point(x=A): return 2\n",
            "def dotted_pat(v):\n",
            "    match v:\n",
            "        case pkg.Val: return 1\n",
            "        case pkg.Sub(): return 2\n",
            "def dotted_deep(v):\n",
            "    match v:\n",
            "        case pkg.sub.Val: return 1\n",
            "        case pkg.sub.Point(): return 2\n",
        ),
    )
    .unwrap();

    // Act & Assert
    assert_eq!(
        extract_ok(&py_f, "match_with.py", Some("with_destr"), SliceKind::Deps).canonical,
        "call:ctx"
    );
    assert_eq!(
        extract_ok(&py_f, "match_with.py", Some("with_sub"), SliceKind::Deps).canonical,
        "call:ctx\nimport:mod.CONST\nimport:mod.arr"
    );
    assert_eq!(
        extract_ok(&py_f, "match_with.py", Some("captures"), SliceKind::Deps).canonical,
        ""
    );
    assert_eq!(
        extract_ok(&py_f, "match_with.py", Some("class_pat"), SliceKind::Deps).canonical,
        "import:mod.Point"
    );
    assert_eq!(
        extract_ok(&py_f, "match_with.py", Some("dotted_pat"), SliceKind::Deps).canonical,
        "import:pkg"
    );
    assert_eq!(
        extract_ok(&py_f, "match_with.py", Some("dotted_deep"), SliceKind::Deps).canonical,
        "import:pkg.sub"
    );
}

#[test]
fn test_rust_let_else_ref_at_and_irrefutable_struct_tuple_struct_patterns() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let rs_f = dir.path().join("rust_pats.rs");
    fs::write(
        &rs_f,
        concat!(
            "use other::{A, B, C, Done, E, S, Status, W};\n",
            "pub fn let_else_single(s: Status) -> i32 {\n",
            "    let Done = s else { return 0; };\n",
            "    1\n",
            "}\n",
            "pub fn let_else_tuple(pair: (Status, i32)) -> i32 {\n",
            "    let (Done, x) = pair else { return 0; };\n",
            "    x\n",
            "}\n",
            "pub fn ref_and_at(v: i32) -> i32 {\n",
            "    match v { ref C => 1, E @ 1 => 2, ref E @ 2 => 3, _ => 0 }\n",
            "}\n",
            "pub fn at_rhs(v: Status) -> i32 {\n",
            "    match v { E @ Done => 1, _ => 0 }\n",
            "}\n",
            "pub fn irref_struct(s: S, w: W, r: &i32) -> i32 {\n",
            "    let S { x: A } = s;\n",
            "    let S { x: (A, B) } = s;\n",
            "    let W(B) = w;\n",
            "    let &A = r;\n",
            "    0\n",
            "}\n",
            "pub fn param_wrap(W(B): W) -> i32 { 0 }\n",
            "pub fn refut_struct(s: S, w: W) -> i32 {\n",
            "    match (s, w) { (S { x: C }, W(Done)) => 1, _ => 0 }\n",
            "}\n",
        ),
    )
    .unwrap();

    // Act & Assert
    for sel in ["let_else_single", "let_else_tuple", "at_rhs"] {
        assert_eq!(
            extract_ok(&rs_f, "rust_pats.rs", Some(sel), SliceKind::Deps).canonical,
            "import:other::Done\nimport:other::Status",
            "{sel}"
        );
    }
    assert_eq!(
        extract_ok(&rs_f, "rust_pats.rs", Some("ref_and_at"), SliceKind::Deps).canonical,
        ""
    );
    assert_eq!(
        extract_ok(&rs_f, "rust_pats.rs", Some("irref_struct"), SliceKind::Deps).canonical,
        "import:other::A\nimport:other::B\nimport:other::S\nimport:other::W"
    );
    assert_eq!(
        extract_ok(&rs_f, "rust_pats.rs", Some("param_wrap"), SliceKind::Deps).canonical,
        "import:other::B\nimport:other::W"
    );
    assert_eq!(
        extract_ok(&rs_f, "rust_pats.rs", Some("refut_struct"), SliceKind::Deps).canonical,
        "import:other::C\nimport:other::Done\nimport:other::S\nimport:other::W"
    );
}

#[test]
fn test_rust_irrefutable_destructuring_lowercase_bindings_shadow_imports() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let rs_f = dir.path().join("rust_lower_pats.rs");
    fs::write(
        &rs_f,
        concat!(
            "use other::{S, W, a, b};\n",
            "pub fn irref_struct_bindings(s: S, w: W, r: &i32) -> i32 {\n",
            "    let S { x: a } = s;\n",
            "    let S { x: (a, b) } = s;\n",
            "    let W(b) = w;\n",
            "    let &a = r;\n",
            "    0\n",
            "}\n",
            "pub fn param_wrap_binding(W(b): W) -> i32 { 0 }\n",
        ),
    )
    .unwrap();

    // Act & Assert
    assert_eq!(
        extract_ok(
            &rs_f,
            "rust_lower_pats.rs",
            Some("irref_struct_bindings"),
            SliceKind::Deps
        )
        .canonical,
        "import:other::S\nimport:other::W"
    );
    assert_eq!(
        extract_ok(
            &rs_f,
            "rust_lower_pats.rs",
            Some("param_wrap_binding"),
            SliceKind::Deps
        )
        .canonical,
        "import:other::W"
    );
}

#[test]
fn test_rust_extern_crate_and_inline_mod_scoped_deps() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let rs_f = dir.path().join("lib.rs");
    fs::write(
        &rs_f,
        concat!(
            "extern crate foo as bar;\n",
            "pub fn run() { bar::execute(); }\n",
            "pub mod inner {\n",
            "    use crate::crypto::verify as v;\n",
            "    pub fn check() { v(); bar::audit(); }\n",
            "}\n",
        ),
    )
    .unwrap();

    // Act
    let file_deps = extract_ok(&rs_f, "lib.rs", None, SliceKind::Deps);
    let run_deps = extract_ok(&rs_f, "lib.rs", Some("run"), SliceKind::Deps);
    let mod_deps = extract_ok(&rs_f, "lib.rs", Some("inner"), SliceKind::Deps);
    let fn_deps = extract_ok(&rs_f, "lib.rs", Some("inner.check"), SliceKind::Deps);

    // Assert
    assert_eq!(
        file_deps.canonical,
        "import:crate::crypto::verify\nimport:foo"
    );
    assert_eq!(run_deps.canonical, "call:foo::execute\nimport:foo");
    assert_eq!(
        mod_deps.canonical,
        "call:crate::crypto::verify\ncall:foo::audit\nimport:crate::crypto::verify\nimport:foo"
    );
    assert_eq!(
        fn_deps.canonical,
        "call:crate::crypto::verify\ncall:foo::audit\nimport:crate::crypto::verify\nimport:foo"
    );
}

#[test]
fn test_java_overloaded_static_imports_and_type_static_collision_retain_all_deps() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let java_f = dir.path().join("App.java");
    fs::write(
        &java_f,
        concat!(
            "import static com.a.Alpha.helper;\n",
            "import static com.b.Beta.helper;\n",
            "import com.a.Foo;\n",
            "import static com.b.Bar.Foo;\n",
            "class App {\n",
            "    void run() { helper(1); helper(\"x\"); }\n",
            "    void useFoo() { Foo x = Foo; }\n",
            "}\n",
        ),
    )
    .unwrap();

    // Act
    let run_deps = extract_ok(&java_f, "App.java", Some("App.run"), SliceKind::Deps);
    let foo_deps = extract_ok(&java_f, "App.java", Some("App.useFoo"), SliceKind::Deps);

    // Assert: overloaded static imports keep BOTH Alpha.helper and Beta.helper; Foo keeps both
    assert_eq!(
        run_deps.canonical,
        concat!(
            "call:com.a.Alpha.helper\n",
            "call:com.b.Beta.helper\n",
            "import:static com.a.Alpha.helper\n",
            "import:static com.b.Beta.helper"
        )
    );
    assert_eq!(
        foo_deps.canonical,
        "import:com.a.Foo\nimport:static com.b.Bar.Foo"
    );
}

#[test]
fn test_rust_many_inline_mods_with_super_glob_extracts_linearly() {
    use std::fmt::Write as _;

    // Arrange (H2): 3,000 root imports + 8,000 inline `mod m{k} { use super::*; }` inside `fn f`
    let dir = TempDir::new().unwrap();
    let rs_f = dir.path().join("mods.rs");
    let mut src = String::from("use a::{");
    for i in 0..3_000usize {
        if i > 0 {
            src.push(',');
        }
        write!(src, "i{i}").unwrap();
    }
    src.push_str("};\npub fn f() {\n");
    for k in 0..8_000usize {
        writeln!(src, "mod m{k} {{ use super::*; }}").unwrap();
    }
    src.push_str("}\n");
    fs::write(&rs_f, &src).unwrap();

    // Act
    let start = std::time::Instant::now();
    let ev = extract_ok(&rs_f, "mods.rs", Some("f"), SliceKind::Deps);
    let elapsed = start.elapsed();

    // Assert
    assert!(ev.canonical.contains("import:super::*"));
    assert!(
        elapsed < std::time::Duration::from_secs(2),
        "Rust mod_item (deps) took too long: {elapsed:?}"
    );
}

#[test]
fn test_rust_inline_mod_resolves_super_crate_and_impl_outer_attr_deps() {
    // Arrange (M11)
    let dir = TempDir::new().unwrap();
    let rs_v1 = dir.path().join("v1.rs");
    let rs_v2 = dir.path().join("v2.rs");
    let make_src = |ver: &str, cfg_expr: &str| {
        format!(
            concat!(
                "use {ver}::attr;\n",
                "use {ver}::helper;\n",
                "pub struct Auth;\n",
                "#[cfg({cfg})]\n",
                "#[attr]\n",
                "impl Auth {{ pub fn verify() -> bool {{ true }} }}\n",
                "pub mod inner1 {{ use super::helper; pub fn f() {{ helper(); }} }}\n",
                "pub mod outer {{ pub mod inner2 {{ use super::super::*; pub fn g() {{ helper(); }} }} }}\n",
                "pub mod inner3 {{ use crate::*; pub fn h() {{ helper(); }} }}\n",
                "pub mod inner4 {{ pub fn k() {{ super::helper(); }} }}\n",
            ),
            ver = ver,
            cfg = cfg_expr
        )
    };
    fs::write(&rs_v1, make_src("v1", "feature = \"strict\"")).unwrap();
    fs::write(&rs_v2, make_src("v2", "any()")).unwrap();

    // Act & Assert: impl outer attrs drift body+deps, and all super/crate mod paths drift deps
    assert_ne!(
        extract_ok(&rs_v1, "v1.rs", Some("Auth.verify"), SliceKind::Body).sig,
        extract_ok(&rs_v2, "v2.rs", Some("Auth.verify"), SliceKind::Body).sig
    );
    for sel in [
        "Auth.verify",
        "inner1",
        "inner1.f",
        "outer.inner2.g",
        "inner3.h",
        "inner4.k",
    ] {
        let d1 = extract_ok(&rs_v1, "v1.rs", Some(sel), SliceKind::Deps);
        let d2 = extract_ok(&rs_v2, "v2.rs", Some(sel), SliceKind::Deps);
        assert_ne!(
            d1.sig, d2.sig,
            "selector {sel} (deps) failed to drift: v1={:?}, v2={:?}",
            d1.canonical, d2.canonical
        );
    }
}

#[test]
fn test_go_dot_python_star_and_rust_glob_imports_retained_on_unresolved_refs() {
    // Arrange (L4a)
    let dir = TempDir::new().unwrap();
    let go1 = dir.path().join("a1.go");
    let go2 = dir.path().join("a2.go");
    let py1 = dir.path().join("a1.py");
    let py2 = dir.path().join("a2.py");
    let rs1 = dir.path().join("a1.rs");
    let rs2 = dir.path().join("a2.rs");
    fs::write(&go1, "package p\nimport . \"v1/crypto\"\nfunc Run() { Seal() }\nfunc Pure(x int) int { return x }\n").unwrap();
    fs::write(&go2, "package p\nimport . \"v2/crypto\"\nfunc Run() { Seal() }\nfunc Pure(x int) int { return x }\n").unwrap();
    fs::write(
        &py1,
        "from v1 import *\ndef run():\n    return helper()\ndef pure(x):\n    return x\n",
    )
    .unwrap();
    fs::write(
        &py2,
        "from v2 import *\ndef run():\n    return helper()\ndef pure(x):\n    return x\n",
    )
    .unwrap();
    fs::write(
        &rs1,
        "use v1::*;\npub fn run() { helper(); }\npub fn pure(x: i32) -> i32 { x }\n",
    )
    .unwrap();
    fs::write(
        &rs2,
        "use v2::*;\npub fn run() { helper(); }\npub fn pure(x: i32) -> i32 { x }\n",
    )
    .unwrap();

    // Act & Assert
    assert_ne!(
        extract_ok(&go1, "a1.go", Some("Run"), SliceKind::Deps).sig,
        extract_ok(&go2, "a2.go", Some("Run"), SliceKind::Deps).sig
    );
    assert_eq!(
        extract_ok(&go1, "a1.go", Some("Pure"), SliceKind::Deps).canonical,
        ""
    );
    assert_ne!(
        extract_ok(&py1, "a1.py", Some("run"), SliceKind::Deps).sig,
        extract_ok(&py2, "a2.py", Some("run"), SliceKind::Deps).sig
    );
    assert_eq!(
        extract_ok(&py1, "a1.py", Some("pure"), SliceKind::Deps).canonical,
        ""
    );
    assert_ne!(
        extract_ok(&rs1, "a1.rs", Some("run"), SliceKind::Deps).sig,
        extract_ok(&rs2, "a2.rs", Some("run"), SliceKind::Deps).sig
    );
    assert_eq!(
        extract_ok(&rs1, "a1.rs", Some("pure"), SliceKind::Deps).canonical,
        ""
    );
}

#[test]
fn test_python_deferred_imports_inside_def_and_class_bodies_tracked_without_sibling_leak() {
    // Arrange (M3)
    let dir = TempDir::new().unwrap();
    let py1 = dir.path().join("v1.py");
    let py2 = dir.path().join("v2.py");
    let make_src = |ver: &str| {
        format!(
            concat!(
                "def f():\n",
                "    from {ver}.crypto import verify\n",
                "    return verify()\n",
                "def g():\n",
                "    import {ver}.sec as sec\n",
                "    return sec.check()\n",
                "class C:\n",
                "    from {ver} import helper\n",
                "def sibling():\n",
                "    return verify()\n",
            ),
            ver = ver,
        )
    };
    fs::write(&py1, make_src("v1")).unwrap();
    fs::write(&py2, make_src("v2")).unwrap();

    // Act & Assert: `f`, `g`, `C`, and file deps all capture local imports and drift on v1 -> v2;
    // sibling function does NOT inherit `f`'s local import.
    let f1 = extract_ok(&py1, "v1.py", Some("f"), SliceKind::Deps);
    let f2 = extract_ok(&py2, "v2.py", Some("f"), SliceKind::Deps);
    let g1 = extract_ok(&py1, "v1.py", Some("g"), SliceKind::Deps);
    let g2 = extract_ok(&py2, "v2.py", Some("g"), SliceKind::Deps);
    let c1 = extract_ok(&py1, "v1.py", Some("C"), SliceKind::Deps);
    let c2 = extract_ok(&py2, "v2.py", Some("C"), SliceKind::Deps);
    let file1 = extract_ok(&py1, "v1.py", None, SliceKind::Deps);
    let file2 = extract_ok(&py2, "v2.py", None, SliceKind::Deps);
    let sib1 = extract_ok(&py1, "v1.py", Some("sibling"), SliceKind::Deps);
    let sib2 = extract_ok(&py2, "v2.py", Some("sibling"), SliceKind::Deps);

    assert_eq!(
        f1.canonical,
        "call:v1.crypto.verify\nimport:v1.crypto.verify"
    );
    assert_eq!(g1.canonical, "call:v1.sec.check\nimport:v1.sec");
    assert_eq!(c1.canonical, "import:v1.helper");
    assert_eq!(
        file1.canonical,
        "import:v1.crypto.verify\nimport:v1.helper\nimport:v1.sec"
    );
    assert_eq!(sib1.canonical, "call:verify");
    assert_ne!(f1.sig, f2.sig);
    assert_ne!(g1.sig, g2.sig);
    assert_ne!(c1.sig, c2.sig);
    assert_ne!(file1.sig, file2.sig);
    assert_eq!(sib1.sig, sib2.sig);
}

#[test]
fn test_rust_fn_block_use_and_nested_mod_glob_root_isolation() {
    // Arrange (M4, M5, L2)
    let dir = TempDir::new().unwrap();
    let fn_use_v1 = dir.path().join("fn_use_v1.rs");
    let fn_use_v2 = dir.path().join("fn_use_v2.rs");
    let render_fn_use = |pkg: &str| {
        format!(
            concat!(
                "pub fn sign(d: &[u8]) -> Vec<u8> {{\n",
                "    use {pkg}::hmac_sha256;\n",
                "    hmac_sha256(d)\n",
                "}}\n",
                "pub fn glob_fn() {{\n",
                "    use {pkg}_glob::*;\n",
                "    zap();\n",
                "}}\n",
            ),
            pkg = pkg,
        )
    };
    fs::write(&fn_use_v1, render_fn_use("safe_crypto")).unwrap();
    fs::write(&fn_use_v2, render_fn_use("evil_crypto")).unwrap();

    // Root `fn verify` must not drop `mod inner { use ext::*; }`, and `mod inner`'s glob
    // must not leak into unrelated root `fn b()`.
    let mod_glob_v1 = dir.path().join("mod_glob_v1.rs");
    let mod_glob_v2 = dir.path().join("mod_glob_v2.rs");
    let render_mod_glob = |pkg: &str| {
        format!(
            concat!(
                "fn verify() -> bool {{ true }}\n",
                "pub fn b() -> bool {{ let x = 1; x == 1 }}\n",
                "mod inner {{\n",
                "    use {pkg}::*;\n",
                "    pub fn check() -> bool {{ verify() }}\n",
                "}}\n",
            ),
            pkg = pkg,
        )
    };
    fs::write(&mod_glob_v1, render_mod_glob("ext")).unwrap();
    fs::write(&mod_glob_v2, render_mod_glob("evil")).unwrap();

    // Act & Assert: M4 fn-body `use`, glob, and whole-file deps
    let sign1 = extract_ok(&fn_use_v1, "fn_use_v1.rs", Some("sign"), SliceKind::Deps);
    let sign2 = extract_ok(&fn_use_v2, "fn_use_v2.rs", Some("sign"), SliceKind::Deps);
    assert_eq!(
        sign1.canonical,
        "call:safe_crypto::hmac_sha256\nimport:safe_crypto::hmac_sha256"
    );
    assert_ne!(sign1.sig, sign2.sig);
    let glob1 = extract_ok(&fn_use_v1, "fn_use_v1.rs", Some("glob_fn"), SliceKind::Deps);
    assert_eq!(glob1.canonical, "call:zap\nimport:safe_crypto_glob::*");
    let file1 = extract_ok(&fn_use_v1, "fn_use_v1.rs", None, SliceKind::Deps);
    let file2 = extract_ok(&fn_use_v2, "fn_use_v2.rs", None, SliceKind::Deps);
    assert!(file1.canonical.contains("import:safe_crypto::hmac_sha256"));
    assert_ne!(file1.sig, file2.sig);

    // Act & Assert: M5 & L2
    let chk1 = extract_ok(
        &mod_glob_v1,
        "mod_glob_v1.rs",
        Some("inner.check"),
        SliceKind::Deps,
    );
    let chk2 = extract_ok(
        &mod_glob_v2,
        "mod_glob_v2.rs",
        Some("inner.check"),
        SliceKind::Deps,
    );
    assert_eq!(chk1.canonical, "call:verify\nimport:ext::*");
    assert_ne!(chk1.sig, chk2.sig);
    let root_b1 = extract_ok(&mod_glob_v1, "mod_glob_v1.rs", Some("b"), SliceKind::Deps);
    let root_b2 = extract_ok(&mod_glob_v2, "mod_glob_v2.rs", Some("b"), SliceKind::Deps);
    assert_eq!(root_b1.canonical, "");
    assert_eq!(root_b1.sig, root_b2.sig);
}

#[test]
fn test_rust_mod_item_shadowing_and_deep_super_chain() {
    // Arrange (L1, L3)
    use std::fmt::Write as _;
    let dir = TempDir::new().unwrap();
    let shadow_v1 = dir.path().join("shadow_v1.rs");
    let shadow_v2 = dir.path().join("shadow_v2.rs");
    let render_shadow = |pkg: &str| {
        format!(
            concat!(
                "use {pkg}::verify;\n",
                "mod inner {{\n",
                "    use super::*;\n",
                "    fn verify() -> bool {{ false }}\n",
                "    pub fn b() -> bool {{ verify() }}\n",
                "}}\n",
            ),
            pkg = pkg,
        )
    };
    fs::write(&shadow_v1, render_shadow("v1")).unwrap();
    fs::write(&shadow_v2, render_shadow("v2")).unwrap();

    let deep_v1 = dir.path().join("deep_v1.rs");
    let deep_v2 = dir.path().join("deep_v2.rs");
    let render_deep = |pkg: &str| {
        let mut s = format!("use {pkg}::verify;\n");
        for i in 0..18usize {
            writeln!(s, "pub mod m{i} {{ use super::*;").unwrap();
        }
        s.push_str("pub fn run() { verify(); }\n");
        for _ in 0..18usize {
            s.push_str("}\n");
        }
        s
    };
    fs::write(&deep_v1, render_deep("v1")).unwrap();
    fs::write(&deep_v2, render_deep("v2")).unwrap();
    let deep_sel: String = (0..18)
        .map(|i| format!("m{i}"))
        .chain(std::iter::once("run".to_owned()))
        .collect::<Vec<_>>()
        .join(".");

    // Act & Assert: L3 mod own item shadows `use super::*`
    let inner_b1 = extract_ok(&shadow_v1, "shadow_v1.rs", Some("inner.b"), SliceKind::Deps);
    let inner_b2 = extract_ok(&shadow_v2, "shadow_v2.rs", Some("inner.b"), SliceKind::Deps);
    assert_eq!(inner_b1.canonical, "call:verify");
    assert_eq!(inner_b1.sig, inner_b2.sig);

    // Act & Assert: L1 18-level nested `use super::*` resolves cleanly
    let deep1 = extract_ok(&deep_v1, "deep_v1.rs", Some(&deep_sel), SliceKind::Deps);
    let deep2 = extract_ok(&deep_v2, "deep_v2.rs", Some(&deep_sel), SliceKind::Deps);
    assert_eq!(deep1.canonical, "call:v1::verify\nimport:v1::verify");
    assert_ne!(deep1.sig, deep2.sig);
}
