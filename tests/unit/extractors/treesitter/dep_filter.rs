use std::fs;

use tempfile::TempDir;

use crate::errors::ClaimLockError;
use crate::extractors::ExtractorRegistry;
use crate::models::{IssueKind, SliceKind};

#[test]
fn test_dep_filter_file_level_prefix_and_exists_ignore_unrelated_import_churn() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let old_java = concat!(
        "import com.fasterxml.jackson.core.type.TypeReference;\n",
        "import com.fasterxml.jackson.databind.ObjectMapper;\n",
        "class Guardrail { ObjectMapper om = new ObjectMapper(); }\n",
    );
    let new_java = concat!(
        "import com.fasterxml.jackson.databind.ObjectMapper;\n",
        "import java.lang.reflect.Type;\n",
        "class Guardrail { ObjectMapper om = new ObjectMapper(); }\n",
    );
    let removed_java = "import java.lang.reflect.Type;\nclass Guardrail {}\n";
    fs::write(dir.path().join("old.java"), old_java).unwrap();
    fs::write(dir.path().join("new.java"), new_java).unwrap();
    fs::write(dir.path().join("removed.java"), removed_java).unwrap();

    // Act
    let mut reg = ExtractorRegistry::new();
    let sel = "[dep=\"com.fasterxml.jackson.databind.ObjectMapper\"]";
    let old_deps = reg
        .extract(dir.path(), "old.java", Some(sel), SliceKind::Deps)
        .unwrap();
    let new_deps = reg
        .extract(dir.path(), "new.java", Some(sel), SliceKind::Deps)
        .unwrap();
    let new_exists = reg
        .extract(dir.path(), "new.java", Some(sel), SliceKind::Exists)
        .unwrap();
    let removed_err = reg
        .extract(dir.path(), "removed.java", Some(sel), SliceKind::Exists)
        .unwrap_err();

    // Assert
    assert_eq!(old_deps.sig, new_deps.sig);
    assert_eq!(
        new_deps.canonical,
        "import:com.fasterxml.jackson.databind.ObjectMapper"
    );
    assert_eq!(new_exists.canonical, "exists");
    assert!(matches!(
        removed_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ..
        }
    ));
}

#[test]
fn test_dep_filter_rust_crate_prefix_avoids_local_wrapper_and_unrelated_crates() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let old_rs = concat!(
        "use pubgrub::{Dependencies, DependencyProvider, Range};\n",
        "use std::convert::Infallible;\n",
    );
    let new_rs = concat!(
        "use crate::pubgrub::Range;\n",
        "use pubgrub::{Dependencies, DependencyProvider};\n",
        "use pubgrub_extra::Helper;\n",
    );
    fs::write(dir.path().join("old.rs"), old_rs).unwrap();
    fs::write(dir.path().join("new.rs"), new_rs).unwrap();

    // Act
    let mut reg = ExtractorRegistry::new();
    let old_exists = reg
        .extract(
            dir.path(),
            "old.rs",
            Some("[dep=\"pubgrub\"]"),
            SliceKind::Exists,
        )
        .unwrap();
    let new_exists = reg
        .extract(
            dir.path(),
            "new.rs",
            Some("[dep=\"pubgrub\"]"),
            SliceKind::Exists,
        )
        .unwrap();
    let new_deps = reg
        .extract(
            dir.path(),
            "new.rs",
            Some("[dep=\"pubgrub\"]"),
            SliceKind::Deps,
        )
        .unwrap();

    // Assert: `exists` survives wrapping Range; `deps` matches only `pubgrub::*`, NOT `crate::pubgrub` or `pubgrub_extra`
    assert_eq!(old_exists.sig, new_exists.sig);
    assert_eq!(
        new_deps.canonical,
        "import:pubgrub::Dependencies\nimport:pubgrub::DependencyProvider"
    );
}

#[test]
fn test_dep_filter_symbol_scoped_regex_and_unsupported_slice() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let src = concat!(
        "from starlette.responses import HTMLResponse, JSONResponse\n",
        "from typing import Protocol\n",
        "def render():\n",
        "    return HTMLResponse('ok')\n",
    );
    fs::write(dir.path().join("responses.py"), src).unwrap();

    // Act
    let mut reg = ExtractorRegistry::new();
    let file_regex = reg
        .extract(
            dir.path(),
            "responses.py",
            Some("[dep~=\"^starlette\\\\.responses\\\\.\"]"),
            SliceKind::Deps,
        )
        .unwrap();
    let sym_dep = reg
        .extract(
            dir.path(),
            "responses.py",
            Some("render[dep=\"starlette.responses\"]"),
            SliceKind::Exists,
        )
        .unwrap();
    let wrong_slice = reg
        .extract(
            dir.path(),
            "responses.py",
            Some("[dep=\"starlette.responses\"]"),
            SliceKind::Body,
        )
        .unwrap_err();
    let empty_err = reg
        .extract(
            dir.path(),
            "responses.py",
            Some("[dep=\"\"]"),
            SliceKind::Deps,
        )
        .unwrap_err();

    // Assert
    assert_eq!(
        file_regex.canonical,
        "import:starlette.responses.HTMLResponse\nimport:starlette.responses.JSONResponse"
    );
    assert_eq!(sym_dep.canonical, "exists");
    assert!(matches!(
        wrong_slice,
        ClaimLockError::TargetResolution {
            kind: IssueKind::UnsupportedSlice,
            ..
        }
    ));
    assert!(matches!(
        empty_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::InvalidTarget,
            ..
        }
    ));
}

#[test]
fn test_dep_filter_go_implicit_multi_const_does_not_collide_in_memo() {
    use crate::extractors::languages::{LanguageId, parse_source};
    use crate::extractors::treesitter::{ParsedSource, extract_compact_from_tree_cached};

    // Arrange: C and D share the same Go const_spec node but inherit distinct value expressions
    let src = concat!(
        "package p\n",
        "import (\n",
        "    \"example.com/pkg/a\"\n",
        "    \"example.com/pkg/b\"\n",
        ")\n",
        "const (\n",
        "    A, B = a.Foo(), b.Bar()\n",
        "    C, D\n",
        ")\n",
    );
    let tree = parse_source(LanguageId::Go, src).unwrap();
    let parsed = ParsedSource::new(LanguageId::Go, src.to_owned(), tree);

    // Act: compact extraction (used by `claimlock check`) must isolate C's and D's filtered deps
    let c_a = extract_compact_from_tree_cached(
        &parsed,
        Some("C[dep=\"example.com/pkg/a\"]"),
        SliceKind::Exists,
        "consts.go#C[dep=\"example.com/pkg/a\"]",
    )
    .unwrap();
    let d_a = extract_compact_from_tree_cached(
        &parsed,
        Some("D[dep=\"example.com/pkg/a\"]"),
        SliceKind::Exists,
        "consts.go#D[dep=\"example.com/pkg/a\"]",
    )
    .unwrap_err();
    let d_b = extract_compact_from_tree_cached(
        &parsed,
        Some("D[dep=\"example.com/pkg/b\"]"),
        SliceKind::Deps,
        "consts.go#D[dep=\"example.com/pkg/b\"]",
    )
    .unwrap();

    // Assert
    assert!(c_a.snapshot.is_none());
    assert!(matches!(
        d_a,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ..
        }
    ));
    assert_eq!(
        d_b.snapshot.as_deref(),
        Some("call:example.com/pkg/b.Bar\nimport:example.com/pkg/b")
    );
}
