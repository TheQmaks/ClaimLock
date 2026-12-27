use super::*;
use crate::errors::ClaimLockError;
use crate::extractors::languages::{LanguageId, parse_source};
use crate::extractors::treesitter::tests::extract_from_tree;
use crate::models::{IssueKind, SliceKind};

fn assert_broken_import(lang: LanguageId, src: &str, sel: &str, slice: SliceKind) {
    let tree = parse_source(lang, src).unwrap();
    let res = extract_from_tree(lang, src, &tree, Some(sel), slice, "broken#sym");
    assert!(
        matches!(
            res,
            Err(ClaimLockError::TargetResolution {
                kind: IssueKind::Broken,
                ..
            })
        ),
        "expected Broken import error for {lang:?} ({src:?}), sexp={}, got {res:?}",
        tree.root_node().to_sexp()
    );
}

#[test]
fn test_import_parse_error_guard_catches_python_conditional_imports() {
    // Arrange & Act & Assert: broken imports inside top-level `if` and `try` blocks fail closed
    assert_broken_import(
        LanguageId::Python,
        "if TYPE_CHECKING:\n    from mypkg import Client as\n\ndef handle(c):\n    return Client.send(c)\n",
        "handle",
        SliceKind::Deps,
    );
    assert_broken_import(
        LanguageId::Python,
        "try:\n    import orjson as\nexcept ImportError:\n    import json as orjson\n\ndef parse(raw):\n    return orjson.loads(raw)\n",
        "parse",
        SliceKind::Deps,
    );
}

#[test]
fn test_import_parse_error_guard_catches_whitespace_and_delimiter_variants() {
    // Arrange & Act & Assert: direct delimiter unit checks
    assert!(looks_like_import_statement(LanguageId::Go, "import`fmt`"));
    assert!(looks_like_import_statement(
        LanguageId::Rust,
        "use::std::io"
    ));
    assert!(looks_like_import_statement(LanguageId::Rust, "use{a, b}"));
    assert!(!looks_like_import_statement(
        LanguageId::Rust,
        "user_id = 1"
    ));
    assert!(!looks_like_import_statement(
        LanguageId::TypeScript,
        "import('mod')"
    ));

    // Arrange & Act & Assert: end-to-end AST guard checks across languages
    for (lang, src, sel, slice) in [
        (
            LanguageId::Python,
            "from.pkg import client as\n\ndef run():\n    return 1\n",
            "run",
            SliceKind::Deps,
        ),
        (
            LanguageId::Python,
            "import\torjson as\n\ndef run():\n    return 1\n",
            "run",
            SliceKind::Deps,
        ),
        (
            LanguageId::TypeScript,
            "import\t{ x from \"pkg\";\nexport function run() { return 1; }\n",
            "run",
            SliceKind::Deps,
        ),
        (
            LanguageId::TypeScript,
            "import* as pkg from;\nexport function run() { return 1; }\n",
            "run",
            SliceKind::Deps,
        ),
        (
            LanguageId::Go,
            "package p\nimport\t\nfunc Keep() {}\n",
            "Keep",
            SliceKind::Signature,
        ),
        (
            LanguageId::Go,
            "package p\nimport a b `fmt`\nfunc Keep() {}\n",
            "Keep",
            SliceKind::Signature,
        ),
        (
            LanguageId::Rust,
            "pub(crate)use std::io as;\npub fn run() {}\n",
            "run",
            SliceKind::Deps,
        ),
    ] {
        assert_broken_import(lang, src, sel, slice);
    }
}

#[test]
fn test_import_parse_error_guard_catches_comment_and_line_continuation_variants() {
    assert!(looks_like_import_statement(
        LanguageId::TypeScript,
        "import/*c*/{ a"
    ));
    assert!(looks_like_import_statement(
        LanguageId::Python,
        "import\\\n os as"
    ));
    assert!(looks_like_import_statement(
        LanguageId::Python,
        "from\\\n os import"
    ));
    assert!(looks_like_import_statement(
        LanguageId::Rust,
        "pub/*c*/use std::io as;"
    ));

    for (lang, src, sel, slice) in [
        (
            LanguageId::Rust,
            "pub/*c*/use std::io as;\npub fn run() {}\n",
            "run",
            SliceKind::Deps,
        ),
        (
            LanguageId::TypeScript,
            "import/*c*/{ a from \"mod\";\nexport function run() { return a(); }\n",
            "run",
            SliceKind::Deps,
        ),
        (
            LanguageId::Python,
            "import\\\n os as\ndef run():\n    return os.getcwd()\n",
            "run",
            SliceKind::Deps,
        ),
        (
            LanguageId::Python,
            "from\\\n os import\ndef run():\n    return 1\n",
            "run",
            SliceKind::Deps,
        ),
    ] {
        assert_broken_import(lang, src, sel, slice);
    }
}

#[test]
fn test_rust_import_guard_handles_nested_block_comments_and_pub_visibility_comments() {
    // Arrange & Act & Assert: direct heuristic checks
    assert!(looks_like_import_statement(
        LanguageId::Rust,
        "pub /* a /* b */ c */ use 123;"
    ));
    assert!(looks_like_import_statement(
        LanguageId::Rust,
        "/* outer /* inner */ tail */ use 123;"
    ));
    assert!(looks_like_import_statement(
        LanguageId::Rust,
        "pub(/* ) */ crate) use 123;"
    ));
    assert!(looks_like_import_statement(
        LanguageId::Rust,
        "pub(// )\ncrate) use 123;"
    ));
    assert!(looks_like_import_statement(
        LanguageId::Rust,
        "pub(in /* a /* ) */ b */ super // )\n) /* c /* d */ e */ use 123;"
    ));
    assert!(!looks_like_import_statement(
        LanguageId::Rust,
        "pub(/* unclosed ) crate) use 123;"
    ));
    assert!(!looks_like_import_statement(
        LanguageId::Rust,
        "pub(/* ) */ crate) fn use_helper() {}"
    ));

    // Arrange & Act & Assert: end-to-end AST guard fails closed on broken Rust imports
    for src in [
        "pub /* a /* b */ c */ use 123;\npub fn f() { Bar::x(); }\n",
        "pub(/* ) */ crate) use 123;\npub fn f() { Bar::x(); }\n",
        "pub(// )\ncrate) use 123;\npub fn f() { Bar::x(); }\n",
    ] {
        assert_broken_import(LanguageId::Rust, src, "f", SliceKind::Deps);
    }
}

#[test]
fn test_python_future_import_syntax_error_fails_closed() {
    assert_broken_import(
        LanguageId::Python,
        "from __future__ import , annotations\ndef f():\n    return 1\n",
        "f",
        SliceKind::Deps,
    );
}

#[test]
fn test_import_parse_error_guard_catches_swallowed_imports_without_false_positives() {
    // Arrange & Act & Assert: imports swallowed inside error-bearing preceding constructs fail closed
    assert_broken_import(
        LanguageId::Rust,
        "fn broken( {\nuse std::collections::HashMap;\n}\npub fn run() { let _ = HashMap::<i32, i32>::new(); }\n",
        "run",
        SliceKind::Deps,
    );
    assert_broken_import(
        LanguageId::TypeScript,
        "const x = (\nimport { foo } from './mod';\nexport function run() { return foo(); }\n",
        "run",
        SliceKind::Deps,
    );
    assert_broken_import(
        LanguageId::Java,
        "package com.a;\n@Bad(\nimport java.util.List;\npublic class C { public List<String> run() { return null; } }\n",
        "C.run",
        SliceKind::Deps,
    );

    // Arrange & Act & Assert: unrelated syntax error in another function does NOT break healthy sibling
    let rust_unrelated = "use std::fs;\npub fn broken() { let x = ; }\npub fn healthy() { let _ = fs::read(\"a\"); }\n";
    let rs_tree = parse_source(LanguageId::Rust, rust_unrelated).unwrap();
    let rs_ev = extract_from_tree(
        LanguageId::Rust,
        rust_unrelated,
        &rs_tree,
        Some("healthy"),
        SliceKind::Deps,
        "ok.rs#healthy",
    )
    .unwrap();
    assert!(rs_ev.canonical.contains("import:std::fs"));

    // Dynamic `import(...)` inside a broken TS function must NOT be mistaken for a broken static import
    let ts_dynamic = "import { helper } from './h';\nexport function broken() { const p = import('./dyn' ; }\nexport function healthy() { return helper(); }\n";
    let ts_tree = parse_source(LanguageId::TypeScript, ts_dynamic).unwrap();
    let ts_ev = extract_from_tree(
        LanguageId::TypeScript,
        ts_dynamic,
        &ts_tree,
        Some("healthy"),
        SliceKind::Deps,
        "ok.ts#healthy",
    )
    .unwrap();
    assert!(ts_ev.canonical.contains("import:./h.helper"));
}

#[test]
fn test_import_parse_error_guard_catches_rust_extern_crate_and_python_semicolon_from() {
    // Arrange & Act & Assert: broken Rust `extern crate` and Python `; from ...` fail closed
    assert_broken_import(
        LanguageId::Rust,
        "extern crate foo as ;\npub fn f() { bar::x(); }\n",
        "f",
        SliceKind::Deps,
    );
    assert_broken_import(
        LanguageId::Python,
        "x = 1; from crypto imp verify\ndef f():\n    return verify()\n",
        "f",
        SliceKind::Deps,
    );

    // Unrelated broken `yield from` / `raise ... from` in another Python function must NOT trigger
    let py_ok = "from crypto import verify\ndef broken():\n    yield from [\ndef healthy():\n    return verify()\n";
    let py_tree = parse_source(LanguageId::Python, py_ok).unwrap();
    let py_ev = extract_from_tree(
        LanguageId::Python,
        py_ok,
        &py_tree,
        Some("healthy"),
        SliceKind::Deps,
        "ok.py#healthy",
    )
    .unwrap();
    assert_eq!(py_ev.canonical, "call:crypto.verify\nimport:crypto.verify");
}

#[test]
fn test_import_parse_error_guard_catches_rust_broken_extern_crate_and_java_broken_package() {
    // Arrange & Act & Assert (M8 + L4c)
    for broken_rs in [
        "extern crate ;\npub fn run() { foo::bar(); }\n",
        "extern crate 123;\npub fn run() { foo::bar(); }\n",
        "#[macro_use]\nextern crate 123;\npub fn run() { foo::bar(); }\n",
        "pub extern crate ;\npub fn run() { foo::bar(); }\n",
    ] {
        assert_broken_import(LanguageId::Rust, broken_rs, "run", SliceKind::Deps);
    }
    // Unrelated broken `extern "C" fn` must NOT trigger import guard
    let rs_abi = "use foo::bar;\nextern \"C\" fn broken( {\npub fn run() { bar(); }\n";
    let rs_tree = parse_source(LanguageId::Rust, rs_abi).unwrap();
    let rs_ev = extract_from_tree(
        LanguageId::Rust,
        rs_abi,
        &rs_tree,
        Some("run"),
        SliceKind::Deps,
        "abi.rs#run",
    )
    .unwrap();
    assert!(rs_ev.canonical.contains("import:foo::bar"));

    // Broken Java `package ;` must fail closed for `(deps)` and qualified overload resolution
    assert_broken_import(
        LanguageId::Java,
        "package ;\nimport other.Box;\nclass Bad { void f() { Box.x(); } }\n",
        "Bad.f",
        SliceKind::Deps,
    );
}

#[test]
fn test_import_parse_error_guard_catches_broken_top_level_cjs_require_without_breaking_sibling() {
    // Arrange & Act & Assert (Pass 35 #14)
    assert_broken_import(
        LanguageId::JavaScript,
        "const path = require('node:path' + );\nfunction f(p) { return path.join(p); }\n",
        "f",
        SliceKind::Deps,
    );

    // Unrelated broken require inside a sibling function body must NOT break healthy sibling
    let sibling_src = concat!(
        "const path = require('node:path');\n",
        "function broken() { const x = require('bad' + ); }\n",
        "function healthy(p) { return path.join(p); }\n",
    );
    let tree = parse_source(LanguageId::JavaScript, sibling_src).unwrap();
    let ev = extract_from_tree(
        LanguageId::JavaScript,
        sibling_src,
        &tree,
        Some("healthy"),
        SliceKind::Deps,
        "ok.js#healthy",
    )
    .unwrap();
    assert_eq!(ev.canonical, "call:node:path.join\nimport:node:path");
}

#[test]
fn test_import_guard_catches_broken_require_with_intervening_js_comment() {
    // Arrange & Act & Assert (Pass 36 #9)
    assert_broken_import(
        LanguageId::JavaScript,
        "const = require /* c */ ('pkg'\nconst y = 1;\nexport function f() { return 1; }\n",
        "f",
        SliceKind::Deps,
    );
}

#[test]
fn test_import_guard_catches_broken_top_level_cjs_require_lhs_member_and_shadow() {
    // Arrange & Act & Assert (Pass 37 #4): errored top-level decls with require fail closed
    for (lang, src) in [
        (
            LanguageId::JavaScript,
            "const { foo = require('./secret');\nfunction target() { return foo(); }\n",
        ),
        (
            LanguageId::JavaScript,
            "const foo = require('./secret').;\nfunction target() { return foo(); }\n",
        ),
        (
            LanguageId::JavaScript,
            "const require = ;\nconst foo = require('./secret');\nfunction target() { return foo(); }\n",
        ),
        (
            LanguageId::TypeScript,
            "const { foo = require('./secret');\nexport function target() { return foo(); }\n",
        ),
    ] {
        assert_broken_import(lang, src, "target", SliceKind::Deps);
    }

    // Healthy sibling isolation: broken require decl inside a sibling function body does NOT break target
    let sibling_src = concat!(
        "const path = require('node:path');\n",
        "function broken() { const { x = require('./bad'); }\n",
        "function healthy(p) { return path.join(p); }\n",
    );
    let tree = parse_source(LanguageId::JavaScript, sibling_src).unwrap();
    let ev = extract_from_tree(
        LanguageId::JavaScript,
        sibling_src,
        &tree,
        Some("healthy"),
        SliceKind::Deps,
        "ok.js#healthy",
    )
    .unwrap();
    assert_eq!(ev.canonical, "call:node:path.join\nimport:node:path");
}

#[test]
fn test_import_guard_pass42_ts_import_alias_broken_fails_closed_and_valid_passes() {
    use crate::errors::ClaimLockError;
    use crate::models::IssueKind;

    // Arrange: broken TypeScript `import_alias` (missing RHS or broken member) must fail closed.
    let broken_cases = [
        "export import foo = ;\nexport function healthy() { return 1; }\n",
        "import foo = NS.;\nexport function healthy() { return 1; }\n",
        "export import foo = NS.;\nexport function healthy() { return 1; }\n",
    ];
    for src in broken_cases {
        let tree = parse_source(LanguageId::TypeScript, src).unwrap();
        let file_res = extract_from_tree(
            LanguageId::TypeScript,
            src,
            &tree,
            None,
            SliceKind::Deps,
            "broken.ts",
        );
        assert!(
            matches!(
                file_res,
                Err(ClaimLockError::TargetResolution {
                    kind: IssueKind::Broken,
                    ..
                })
            ),
            "expected Broken on file deps for {src:?}, got {file_res:?}"
        );
        let sym_res = extract_from_tree(
            LanguageId::TypeScript,
            src,
            &tree,
            Some("healthy"),
            SliceKind::Deps,
            "broken.ts#healthy",
        );
        assert!(
            matches!(
                sym_res,
                Err(ClaimLockError::TargetResolution {
                    kind: IssueKind::Broken,
                    ..
                })
            ),
            "expected Broken on sibling deps for {src:?}, got {sym_res:?}"
        );
    }

    // Valid import_alias (`import foo = require(...)` and `export import Foo = NS.Foo`) extracts cleanly.
    let valid_src = "\
namespace NS { export const Foo = 1; }
export import Foo = NS.Foo;
export function healthy() { return Foo; }
";
    let valid_tree = parse_source(LanguageId::TypeScript, valid_src).unwrap();
    let ev = extract_from_tree(
        LanguageId::TypeScript,
        valid_src,
        &valid_tree,
        Some("healthy"),
        SliceKind::Deps,
        "ok.ts#healthy",
    )
    .unwrap();
    assert!(!ev.canonical.contains("broken"));
}
