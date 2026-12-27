use std::fmt::Write as _;

use crate::errors::ClaimLockError;
use crate::extractors::languages::{
    LanguageId, MAX_IMPORT_BYTES, extract_imports_checked, parse_source,
};
use crate::extractors::treesitter::{ParsedSource, extract_from_tree_cached};
use crate::models::{IssueKind, SliceKind};

#[test]
fn test_js_ts_import_budget_exhaustion_fails_closed_for_deps() {
    // Arrange: 1 KiB module specifier fanned out past MAX_IMPORT_BYTES, followed by a real import
    let long_mod = "x".repeat(1_000);
    let mut src = String::from("import { ");
    for i in 0..300usize {
        if i > 0 {
            src.push_str(", ");
        }
        write!(src, "Q{i}").unwrap();
    }
    writeln!(src, " }} from \"{long_mod}\";").unwrap();
    src.push_str("import { run } from \"safe-lib\";\nexport function f() { return run(); }\n");
    let tree = parse_source(LanguageId::TypeScript, &src).unwrap();

    // Act
    let (map, all, exhausted) =
        extract_imports_checked(LanguageId::TypeScript, tree.root_node(), src.as_bytes());
    let total_bytes: usize = map.iter().map(|(k, v)| k.len() + v.len()).sum::<usize>()
        + all.iter().map(String::len).sum::<usize>();
    let parsed = ParsedSource::new(LanguageId::TypeScript, src, tree);
    let sym_err =
        extract_from_tree_cached(&parsed, Some("f"), SliceKind::Deps, "m.ts#f").unwrap_err();
    let file_err = extract_from_tree_cached(&parsed, None, SliceKind::Deps, "m.ts").unwrap_err();

    // Assert: budget flags exhaustion and both symbol and file (deps) fail closed as Broken
    assert!(exhausted);
    assert!(total_bytes <= MAX_IMPORT_BYTES);
    for err in [sym_err, file_err] {
        assert!(matches!(
            err,
            ClaimLockError::TargetResolution {
                kind: IssueKind::Broken,
                ref detail,
                ..
            } if detail.contains("import")
        ));
    }
}

#[test]
fn test_ts_import_equals_require_and_esm_barrel_reexports_captured_in_deps() {
    // Arrange
    let src = concat!(
        "import fs = require(\"node:fs\");\n",
        "export { x, \"y-z\" as yz } from \"./a\";\n",
        "export * from \"./b\";\n",
        "export * as ns from \"./c\";\n",
        "export function test() { return fs.readFileSync(\"p\"); }\n",
    );
    let tree = parse_source(LanguageId::TypeScript, src).unwrap();
    let parsed = ParsedSource::new(LanguageId::TypeScript, src.to_owned(), tree);

    // Act
    let file_deps = extract_from_tree_cached(&parsed, None, SliceKind::Deps, "a.ts").unwrap();
    let fn_deps =
        extract_from_tree_cached(&parsed, Some("test"), SliceKind::Deps, "a.ts#test").unwrap();

    // Assert
    assert_eq!(
        file_deps.canonical,
        "import:./a.x\nimport:./a.y-z\nimport:./b.*\nimport:./c\nimport:node:fs"
    );
    assert_eq!(
        fn_deps.canonical,
        "call:node:fs.readFileSync\nimport:node:fs"
    );
}

#[test]
fn test_commonjs_require_bindings_destructured_member_and_bare_tracked_in_deps() {
    // Arrange (M6)
    let src = concat!(
        "const { run, a: aliased, \"x-y\": xy, d = 1 } = require(\"safe-lib\");\n",
        "const lib = require(\"safe-lib2\");\n",
        "const go = require(\"safe-lib3\").go;\n",
        "require(\"side-effect\");\n",
        "function f() {\n",
        "    return run() + lib.go() + go() + aliased() + xy() + d();\n",
        "}\n",
    );
    let tree = parse_source(LanguageId::JavaScript, src).unwrap();
    let parsed = ParsedSource::new(LanguageId::JavaScript, src.to_owned(), tree);

    // Act
    let fn_deps =
        extract_from_tree_cached(&parsed, Some("f"), SliceKind::Deps, "app.js#f").unwrap();
    let file_deps = extract_from_tree_cached(&parsed, None, SliceKind::Deps, "app.js").unwrap();

    // Assert
    assert!(fn_deps.canonical.contains("call:safe-lib.run"));
    assert!(fn_deps.canonical.contains("call:safe-lib2.go"));
    assert!(fn_deps.canonical.contains("call:safe-lib3.go"));
    assert!(fn_deps.canonical.contains("call:safe-lib.a"));
    assert!(fn_deps.canonical.contains("call:safe-lib.x-y"));
    assert!(fn_deps.canonical.contains("call:safe-lib.d"));
    assert!(fn_deps.canonical.contains("import:safe-lib.run"));
    assert!(fn_deps.canonical.contains("import:safe-lib2"));
    assert!(file_deps.canonical.contains("import:safe-lib.run"));
    assert!(file_deps.canonical.contains("import:safe-lib2"));
    assert!(file_deps.canonical.contains("import:safe-lib3.go"));
    assert!(file_deps.canonical.contains("import:side-effect"));
}

#[test]
fn test_cjs_destructuring_dos_fails_closed_under_import_budget() {
    // Arrange (#2): 50 KiB specifier x 2,500 empty `{}` patterns bypasses entry count if unbudgeted
    let long_spec = "a".repeat(50_000);
    let mut pat = String::from("{");
    for i in 0..2_500usize {
        if i > 0 {
            pat.push(',');
        }
        write!(pat, "p{i}:{{}}").unwrap();
    }
    pat.push('}');
    let src = format!(
        "export function f() {{\n    const {pat} = require(\"{long_spec}\");\n    return 1;\n}}\n"
    );
    let tree = parse_source(LanguageId::TypeScript, &src).unwrap();
    let extracted = crate::extractors::languages::extract_js_ts_imports_checked(
        tree.root_node(),
        src.as_bytes(),
    );
    assert!(extracted.exhausted);

    let parsed = ParsedSource::new(LanguageId::TypeScript, src, tree);

    // Act
    let file_err = extract_from_tree_cached(&parsed, None, SliceKind::Deps, "dos.ts").unwrap_err();
    let fn_err =
        extract_from_tree_cached(&parsed, Some("f"), SliceKind::Deps, "dos.ts#f").unwrap_err();

    // Assert: both file-level and symbol-level deps fail closed cleanly
    for err in [file_err, fn_err] {
        assert!(matches!(
            err,
            ClaimLockError::TargetResolution {
                kind: IssueKind::Broken,
                ..
            }
        ));
    }
}

#[test]
fn test_cjs_nested_non_rest_array_and_empty_object_emit_member_deps() {
    // Arrange (#38)
    let src = concat!(
        "export function f() {\n",
        "    const { a, b: [c] } = require('./mod1');\n",
        "    const { d: [e] } = require('./mod2');\n",
        "    const { g: {} } = require('./mod3');\n",
        "    return [a, c, e, g];\n",
        "}\n",
    );
    let parsed = ParsedSource::new(
        LanguageId::JavaScript,
        src.to_owned(),
        parse_source(LanguageId::JavaScript, src).unwrap(),
    );

    // Act
    let fn_deps =
        extract_from_tree_cached(&parsed, Some("f"), SliceKind::Deps, "app.js#f").unwrap();
    let file_deps = extract_from_tree_cached(&parsed, None, SliceKind::Deps, "app.js").unwrap();

    // Assert
    for res in [&fn_deps.canonical, &file_deps.canonical] {
        assert!(res.contains("import:./mod1.a"), "{res}");
        assert!(res.contains("import:./mod1.b"), "{res}");
        assert!(res.contains("import:./mod2.d"), "{res}");
        assert!(res.contains("import:./mod3.g"), "{res}");
        assert!(!res.lines().any(|l| l == "import:./mod2"), "{res}");
        assert!(!res.lines().any(|l| l == "import:./mod3"), "{res}");
    }
}

#[test]
fn test_ts_import_type_and_static_dynamic_import_deps_include_file_and_symbols() {
    // Arrange (#22)
    let src = concat!(
        "export type ImportTypeAlias = import('./secret_type').Thing;\n",
        "export type BareImportType = import('./bare_type');\n",
        "export function useImportType(\n",
        "    x: import('./inline_type').Val,\n",
        "): import('./ret_type').Res {\n",
        "    return x;\n",
        "}\n",
        "export async function useDynImport() {\n",
        "    const m = await import('./secret_dyn');\n",
        "    return m.run();\n",
        "}\n",
        "const require = (_m: string) => ({});\n",
        "export async function shadowedReqDyn() {\n",
        "    return import('./still_dyn');\n",
        "}\n",
    );
    let parsed = ParsedSource::new(
        LanguageId::TypeScript,
        src.to_owned(),
        parse_source(LanguageId::TypeScript, src).unwrap(),
    );
    let deps = |sel: Option<&str>| {
        extract_from_tree_cached(&parsed, sel, SliceKind::Deps, sel.unwrap_or("t.ts"))
            .unwrap()
            .canonical
    };

    // Act
    let (alias_deps, bare_deps, sig_deps, dyn_deps, shadowed_dyn_deps, file_deps) = (
        deps(Some("ImportTypeAlias")),
        deps(Some("BareImportType")),
        deps(Some("useImportType")),
        deps(Some("useDynImport")),
        deps(Some("shadowedReqDyn")),
        deps(None),
    );

    // Assert
    assert_eq!(alias_deps, "import:./secret_type.Thing");
    assert_eq!(bare_deps, "import:./bare_type");
    assert!(sig_deps.contains("import:./inline_type.Val"), "{sig_deps}");
    assert!(sig_deps.contains("import:./ret_type.Res"), "{sig_deps}");
    assert!(dyn_deps.contains("import:./secret_dyn"), "{dyn_deps}");
    assert!(dyn_deps.contains("call:./secret_dyn.run"), "{dyn_deps}");
    assert_eq!(shadowed_dyn_deps, "import:./still_dyn");
    for expected in [
        "import:./secret_type.Thing",
        "import:./bare_type",
        "import:./inline_type.Val",
        "import:./ret_type.Res",
        "import:./secret_dyn",
        "import:./still_dyn",
    ] {
        assert!(
            file_deps.contains(expected),
            "{expected} missing from {file_deps}"
        );
    }
}

#[test]
fn test_ts_chained_import_type_queries_preserve_full_member_chain() {
    // Arrange (#6)
    let src = concat!(
        "export type T1 = import('./m').First.Second.Third;\n",
        "export type T2 = typeof import('./m').Foo.Bar;\n",
        "export const v1: import('./m').Foo.Bar = null as any;\n",
    );
    let parsed = ParsedSource::new(
        LanguageId::TypeScript,
        src.to_owned(),
        parse_source(LanguageId::TypeScript, src).unwrap(),
    );
    let deps = |sel: Option<&str>| {
        extract_from_tree_cached(&parsed, sel, SliceKind::Deps, sel.unwrap_or("m.ts"))
            .unwrap()
            .canonical
    };

    // Act & Assert
    assert_eq!(deps(Some("T1")), "import:./m.First.Second.Third");
    assert_eq!(deps(Some("T2")), "import:./m.Foo.Bar");
    assert_eq!(deps(Some("v1")), "import:./m.Foo.Bar");
    assert_eq!(
        deps(None),
        "import:./m.First.Second.Third\nimport:./m.Foo.Bar"
    );
}

#[test]
fn test_js_ts_method_computed_property_name_does_not_inherit_require_param_shadowing() {
    // Arrange (#14)
    let src = concat!(
        "export class C {\n",
        "    @dec(require('./dec_mod'))\n",
        "    [require('./key_mod')](require: any) {\n",
        "        return require('./fake_in_body');\n",
        "    }\n",
        "}\n",
        "export const obj = {\n",
        "    [require('./obj_key')](require: any) {\n",
        "        return require('./fake_in_obj');\n",
        "    }\n",
        "};\n",
    );
    let parsed = ParsedSource::new(
        LanguageId::TypeScript,
        src.to_owned(),
        parse_source(LanguageId::TypeScript, src).unwrap(),
    );

    // Act
    let file_deps = extract_from_tree_cached(&parsed, None, SliceKind::Deps, "m.ts")
        .unwrap()
        .canonical;
    let obj_deps = extract_from_tree_cached(&parsed, Some("obj"), SliceKind::Deps, "m.ts#obj")
        .unwrap()
        .canonical;

    // Assert
    for expected in ["import:./dec_mod", "import:./key_mod", "import:./obj_key"] {
        assert!(
            file_deps.contains(expected),
            "missing {expected} in {file_deps}"
        );
    }
    assert!(!file_deps.contains("./fake_in_body"), "{file_deps}");
    assert!(!file_deps.contains("./fake_in_obj"), "{file_deps}");
    assert_eq!(obj_deps, "call:require\nimport:./obj_key");
}

#[test]
fn test_js_ts_await_import_member_and_destructured_deps_avoid_spurious_bare_module() {
    // Arrange (#15)
    let src = concat!(
        "export const helperFn = (await import('./dyn1')).helper;\n",
        "const { destructuredDyn } = await import('./dyn2');\n",
        "export function useDestr() {\n",
        "    return destructuredDyn();\n",
        "}\n",
        "export async function scopedDyn() {\n",
        "    const sub = (await import('./dyn3')).nested.run;\n",
        "    const { localDyn } = await import('./dyn4');\n",
        "    return sub() + localDyn();\n",
        "}\n",
        "export async function standaloneDyn() {\n",
        "    const m = await import('./secret_dyn');\n",
        "    return m.go();\n",
        "}\n",
        "export type TypeOnly = import('./secret_type').Thing;\n",
    );
    let parsed = ParsedSource::new(
        LanguageId::TypeScript,
        src.to_owned(),
        parse_source(LanguageId::TypeScript, src).unwrap(),
    );
    let deps = |sel: Option<&str>| {
        extract_from_tree_cached(&parsed, sel, SliceKind::Deps, sel.unwrap_or("dyn.ts"))
            .unwrap()
            .canonical
    };

    // Act
    let helper_deps = deps(Some("helperFn"));
    let destr_deps = deps(Some("useDestr"));
    let scoped_deps = deps(Some("scopedDyn"));
    let standalone_deps = deps(Some("standaloneDyn"));
    let type_deps = deps(Some("TypeOnly"));
    let file_deps = deps(None);

    // Assert
    assert_eq!(helper_deps, "import:./dyn1.helper");
    assert_eq!(
        destr_deps,
        "call:./dyn2.destructuredDyn\nimport:./dyn2.destructuredDyn"
    );
    assert_eq!(
        scoped_deps,
        "call:./dyn3.nested.run\ncall:./dyn4.localDyn\nimport:./dyn3.nested.run\nimport:./dyn4.localDyn"
    );
    assert_eq!(standalone_deps, "call:./secret_dyn.go\nimport:./secret_dyn");
    assert_eq!(type_deps, "import:./secret_type.Thing");
    for expected in [
        "import:./dyn1.helper",
        "import:./dyn2.destructuredDyn",
        "import:./dyn3.nested.run",
        "import:./dyn4.localDyn",
        "import:./secret_dyn",
        "import:./secret_type.Thing",
    ] {
        assert!(
            file_deps.lines().any(|l| l == expected),
            "missing {expected} in:\n{file_deps}"
        );
    }
    for spurious in [
        "import:./dyn1",
        "import:./dyn2",
        "import:./dyn3",
        "import:./dyn4",
    ] {
        assert!(
            !file_deps.lines().any(|l| l == spurious),
            "spurious bare {spurious} in:\n{file_deps}"
        );
    }
}

#[test]
fn test_ts_pass41_value_and_type_shadowing_for_function_signatures_and_namespaces() {
    // Arrange (Pass 41 #13): ambient/bare `function_signature` shadows values; identifier-named
    // `namespace`/`module` shadows both values and types; string-literal `declare module "foo"`
    // shadows neither.
    let src = concat!(
        "declare function AmbFn(): void;\n",
        "export declare function ExpAmbFn(): void;\n",
        "function SigFn(): void;\n",
        "namespace NsVal { export const x = 1; }\n",
        "declare namespace DeclNs { export type T = number; }\n",
        "module ModIdent { export const y = 2; }\n",
        "declare module \"str-mod\" { export const z: number; }\n",
    );
    let tree = parse_source(LanguageId::TypeScript, src).unwrap();

    // Act
    let extracted = crate::extractors::languages::extract_js_ts_imports_checked(
        tree.root_node(),
        src.as_bytes(),
    );

    // Assert
    for v in ["AmbFn", "ExpAmbFn", "SigFn", "NsVal", "DeclNs", "ModIdent"] {
        assert!(
            extracted.value_shadowed.contains(v),
            "missing value shadow {v}: {:?}",
            extracted.value_shadowed
        );
    }
    for v in ["AmbFn", "ExpAmbFn", "SigFn"] {
        assert!(
            !extracted.type_shadowed.contains(v),
            "function_signature should not shadow type {v}: {:?}",
            extracted.type_shadowed
        );
    }
    for t in ["NsVal", "DeclNs", "ModIdent"] {
        assert!(
            extracted.type_shadowed.contains(t),
            "missing type shadow {t}: {:?}",
            extracted.type_shadowed
        );
    }
    for ignored in ["str-mod", "\"str-mod\""] {
        assert!(!extracted.value_shadowed.contains(ignored));
        assert!(!extracted.type_shadowed.contains(ignored));
    }

    // End-to-end check: `typeof AmbFn` must not resolve to `import type { AmbFn }`
    let e2e = concat!(
        "import type { AmbFn, NsVal } from './types';\n",
        "declare function AmbFn(): void;\n",
        "namespace NsVal { export type Inner = string; }\n",
        "export type T1 = typeof AmbFn;\n",
        "export type T2 = NsVal;\n",
        "export type T3 = typeof NsVal;\n",
    );
    let parsed = ParsedSource::new(
        LanguageId::TypeScript,
        e2e.to_owned(),
        parse_source(LanguageId::TypeScript, e2e).unwrap(),
    );
    for sel in ["T1", "T2", "T3"] {
        let deps = extract_from_tree_cached(&parsed, Some(sel), SliceKind::Deps, sel)
            .unwrap()
            .canonical;
        assert!(
            !deps.contains("./types"),
            "{sel} leaked shadowed type import: {deps:?}"
        );
    }
}

#[test]
fn test_js_ts_imports_pass42_import_alias_block_fn_and_empty_reexport() {
    use super::extract_js_ts_imports_checked;
    use crate::extractors::{LanguageId, parse_source};

    // #13 & #40: root import_alias populates value+type shadows; block-scoped `function Foo` does not.
    let src = "\
import type { Foo, Bar, Baz } from './types';
namespace NS { export const Foo = 1; export const Bar = 2; }
import Foo = NS.Foo;
export import Bar = NS.Bar;
if (cond) {
    function Baz() {}
}
";
    let tree = parse_source(LanguageId::TypeScript, src).unwrap();
    let extracted = extract_js_ts_imports_checked(tree.root_node(), src.as_bytes());
    assert!(extracted.value_shadowed.contains("Foo"));
    assert!(extracted.type_shadowed.contains("Foo"));
    assert!(extracted.value_shadowed.contains("Bar"));
    assert!(extracted.type_shadowed.contains("Bar"));
    assert!(
        !extracted.value_shadowed.contains("Baz"),
        "block-scoped function Baz must not poison root value_shadowed: {:?}",
        extracted.value_shadowed
    );

    // #38: ES2022 empty string export name re-export still emits module dep.
    let reexport_src = "\
export { \"\" as empty } from \"./m\";
export { \"\" as default } from \"./n\";
";
    let re_tree = parse_source(LanguageId::JavaScript, reexport_src).unwrap();
    let re_extracted = extract_js_ts_imports_checked(re_tree.root_node(), reexport_src.as_bytes());
    assert!(re_extracted.map.is_empty());
    assert!(re_extracted.all.contains("./m"));
    assert!(re_extracted.all.contains("./n"));
}

#[test]
fn test_js_ts_pass45_empty_reexport_empty_import_name_param_dec_and_rootblock_var_merge() {
    use crate::extractors::languages::{LanguageId, extract_js_ts_imports_checked, parse_source};

    // #19 + #54 + #44 + #23
    let src = concat!(
        "export {} from './mod';\n",
        "export type {} from './tmod';\n",
        "export * from './star';\n",
        "import { \"\" as empty } from \"./m.mjs\";\n",
        "import type { \"\" as EmptyT } from \"./t.mjs\";\n",
        "var svc = require('./svc.cjs');\n",
        "if (cond) { var svc = () => 'mock'; }\n",
        "var db = require('./db-a.cjs');\n",
        "if (cond) { var db = require('./db-b.cjs'); }\n",
        "class C {\n",
        "    m(@dec(require('./dec_req')) require: any) {\n",
        "        return require('./body_fake');\n",
        "    }\n",
        "}\n",
    );
    let tree = parse_source(LanguageId::TypeScript, src).unwrap();
    let extracted = extract_js_ts_imports_checked(tree.root_node(), src.as_bytes());
    assert!(!extracted.exhausted);

    // #19: empty clause re-export emits bare module (not module.*)
    assert!(extracted.all.contains("./mod"));
    assert!(extracted.all.contains("./tmod"));
    assert!(!extracted.all.contains("./mod.*"));
    assert!(!extracted.all.contains("./tmod.*"));
    assert!(extracted.all.contains("./star.*"));

    // #54: empty string import name emits bare module without trailing dot
    assert_eq!(
        extracted.map.get("empty").map(String::as_str),
        Some("./m.mjs")
    );
    assert_eq!(
        extracted.type_map.get("EmptyT").map(String::as_str),
        Some("./t.mjs")
    );
    assert!(extracted.all.contains("./m.mjs"));
    assert!(extracted.all.contains("./t.mjs"));
    assert!(!extracted.all.contains("./m.mjs."));
    assert!(!extracted.all.contains("./t.mjs."));

    // #23: RootBlock mock overwrite keeps unconditional svc; RootBlock var require preserves both
    assert_eq!(
        extracted.map.get("svc").map(String::as_str),
        Some("./svc.cjs")
    );
    assert!(!extracted.multi_map.contains_key("svc"));
    assert_eq!(
        extracted.map.get("db").map(String::as_str),
        Some("./db-a.cjs")
    );
    assert_eq!(
        extracted.multi_map.get("db").cloned(),
        Some(vec!["./db-a.cjs".to_owned(), "./db-b.cjs".to_owned()])
    );
    assert!(extracted.all.contains("./db-a.cjs"));
    assert!(extracted.all.contains("./db-b.cjs"));

    // #44: param decorator evaluated outside param `require` shadow; body sees param `require`
    assert!(extracted.all.contains("./dec_req"));
    assert!(!extracted.all.contains("./body_fake"));
}
