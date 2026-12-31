use std::fmt::Write;
use std::fs;
use std::sync::Arc;

use tempfile::TempDir;

use super::super::{
    LanguageId, MAX_IMPORT_BYTES, build_cached_symbol_index, extract_imports, node_text,
    parse_source,
};
use crate::errors::ClaimLockError;
use crate::extractors::ExtractorRegistry;
use crate::models::{IssueKind, SliceKind};

#[test]
fn test_js_class_fields_use_property_field_and_callable_detection() {
    // Arrange
    let src = concat!(
        "export class Queue {\n",
        "  maxRetries = 5;\n",
        "  submit = (x) => x + 1;\n",
        "}\n",
    );
    let tree = parse_source(LanguageId::JavaScript, src).unwrap();
    let root = tree.root_node();

    // Act
    let symbols = build_cached_symbol_index(LanguageId::JavaScript, root, src.as_bytes());

    // Assert
    let retries = symbols.get("Queue.maxRetries").unwrap()[0]
        .resolve(root)
        .unwrap();
    assert!(retries.value_node.is_some());
    assert_eq!(node_text(retries.value_node.unwrap(), src.as_bytes()), "5");
    let submit = symbols.get("Queue.submit").unwrap()[0]
        .resolve(root)
        .unwrap();
    assert!(submit.value_node.is_none());
}

#[test]
fn test_ts_method_decorators_export_qualifiers_interface_and_enum_members() {
    // Arrange
    let src = concat!(
        "export interface Broker {\n",
        "  readonly region: string;\n",
        "  publish(topic: string): void;\n",
        "}\n",
        "export enum Mode {\n",
        "  Fast,\n",
        "  Safe = 'safe',\n",
        "}\n",
        "export const TIMEOUT = 30;\n",
        "export class Worker {\n",
        "  @Trace('run')\n",
        "  run(): void {}\n",
        "}\n",
    );
    let tree = parse_source(LanguageId::TypeScript, src).unwrap();
    let root = tree.root_node();

    // Act
    let symbols = build_cached_symbol_index(LanguageId::TypeScript, root, src.as_bytes());

    // Assert
    assert!(symbols.contains_key("Broker.region"));
    assert!(symbols.contains_key("Broker.publish"));
    assert!(symbols.contains_key("Mode.Fast"));
    assert!(
        symbols.get("Mode.Safe").unwrap()[0]
            .resolve(root)
            .unwrap()
            .value_node
            .is_some()
    );
    let timeout = symbols.get("TIMEOUT").unwrap()[0].resolve(root).unwrap();
    let timeout_inline: Vec<&str> = timeout
        .inline_prefix_nodes
        .iter()
        .map(|n| node_text(*n, src.as_bytes()))
        .collect();
    assert_eq!(timeout_inline, vec!["export", "const"]);
    let run = symbols.get("Worker.run").unwrap()[0].resolve(root).unwrap();
    let run_prefixes: Vec<&str> = run
        .prefix_nodes
        .iter()
        .map(|n| node_text(*n, src.as_bytes()))
        .collect();
    assert_eq!(run_prefixes, vec!["@Trace('run')"]);
}

fn inspect_default(lang: LanguageId, src: &str) -> (bool, Option<String>, Vec<String>) {
    let tree = parse_source(lang, src).unwrap();
    let root = tree.root_node();
    let syms = build_cached_symbol_index(lang, root, src.as_bytes());
    let resolved_default = syms.get("default").map(|v| {
        v.iter()
            .map(|m| m.resolve(root).unwrap())
            .collect::<Vec<_>>()
    });
    let has_val = resolved_default
        .as_ref()
        .is_some_and(|v| v.len() == 1 && v[0].value_node.is_some());
    let default_text = resolved_default
        .as_ref()
        .map(|v| node_text(v[0].node, src.as_bytes()).to_owned());
    let keys = syms.selector_paths();
    (has_val, default_text, keys)
}

#[test]
fn test_js_ts_default_exports_index_functions_and_classes() {
    // Arrange
    let named_fn = "export default function App() { return 1; }\n";
    let named_cls = "export default class Widget { run() {} }\n";
    let anon_fn = "export default function() { return 1; }\n";
    let anon_gen = "export default function*() { yield 1; }\n";
    let anon_arrow = "export default (x: number) => x + 1;\n";
    let anon_cls = "export default class { run() {} }\n";

    // Act & Assert
    assert_eq!(
        inspect_default(LanguageId::TypeScript, named_fn),
        (
            false,
            Some("function App() { return 1; }".to_owned()),
            vec!["App".to_owned(), "default".to_owned()],
        )
    );
    assert_eq!(
        inspect_default(LanguageId::TypeScript, named_cls),
        (
            false,
            Some("class Widget { run() {} }".to_owned()),
            vec![
                "Widget".to_owned(),
                "Widget.run".to_owned(),
                "default".to_owned(),
            ],
        )
    );
    assert_eq!(
        inspect_default(LanguageId::JavaScript, anon_fn),
        (
            false,
            Some("function() { return 1; }".to_owned()),
            vec!["default".to_owned()],
        )
    );
    assert_eq!(
        inspect_default(LanguageId::JavaScript, anon_gen),
        (
            false,
            Some("function*() { yield 1; }".to_owned()),
            vec!["default".to_owned()],
        )
    );
    assert_eq!(
        inspect_default(LanguageId::TypeScript, anon_arrow),
        (
            false,
            Some("(x: number) => x + 1".to_owned()),
            vec!["default".to_owned()],
        )
    );
    assert_eq!(
        inspect_default(LanguageId::JavaScript, anon_cls),
        (
            false,
            Some("class { run() {} }".to_owned()),
            vec!["default".to_owned(), "default.run".to_owned()],
        )
    );
}

#[test]
fn test_js_ts_default_exports_index_values_and_export_clauses() {
    // Arrange
    let value_call = "export default defineConfig({ port: 3000 });\n";
    let value_obj = "export default { port: 3000 };\n";
    let value_ident = "const config = { port: 3000 };\nexport default config;\n";
    let value_num = "export default 42;\n";
    let clause_alias = "const foo = 1;\nexport { foo as default, bar };\n";
    let clause_reexport = "export { default } from './other';\n";

    // Act & Assert
    assert_eq!(
        inspect_default(LanguageId::TypeScript, value_call),
        (
            true,
            Some("defineConfig({ port: 3000 })".to_owned()),
            vec!["default".to_owned()],
        )
    );
    assert_eq!(
        inspect_default(LanguageId::JavaScript, value_obj),
        (
            true,
            Some("{ port: 3000 }".to_owned()),
            vec!["default".to_owned()],
        )
    );
    assert_eq!(
        inspect_default(LanguageId::TypeScript, value_ident),
        (
            true,
            Some("config".to_owned()),
            vec!["config".to_owned(), "default".to_owned()],
        )
    );
    assert_eq!(
        inspect_default(LanguageId::JavaScript, value_num),
        (true, Some("42".to_owned()), vec!["default".to_owned()])
    );
    assert_eq!(
        inspect_default(LanguageId::TypeScript, clause_alias),
        (
            false,
            Some("foo as default".to_owned()),
            vec!["default".to_owned(), "foo".to_owned()],
        )
    );
    assert_eq!(
        inspect_default(LanguageId::TypeScript, clause_reexport),
        (
            false,
            Some("default".to_owned()),
            vec!["default".to_owned()],
        )
    );
}

#[test]
fn test_js_ts_default_value_export_supports_all_five_slices() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let frontend = dir.path().join("frontend");
    fs::create_dir_all(&frontend).unwrap();
    fs::write(
        frontend.join("vite.config.ts"),
        concat!(
            "import { defineConfig } from 'vite';\n",
            "import react from '@vitejs/plugin-react';\n",
            "\n",
            "// Vite configuration\n",
            "export default defineConfig({\n",
            "  plugins: [react()],\n",
            "  server: { port: 3000 },\n",
            "});\n",
        ),
    )
    .unwrap();
    let mut reg = ExtractorRegistry::new();
    let target = "frontend/vite.config.ts";

    // Act
    let exists = reg
        .extract(dir.path(), target, Some("default"), SliceKind::Exists)
        .unwrap();
    let value = reg
        .extract(dir.path(), target, Some("default"), SliceKind::Value)
        .unwrap();
    let sig = reg
        .extract(dir.path(), target, Some("default"), SliceKind::Signature)
        .unwrap();
    let body = reg
        .extract(dir.path(), target, Some("default"), SliceKind::Body)
        .unwrap();
    let deps = reg
        .extract(dir.path(), target, Some("default"), SliceKind::Deps)
        .unwrap();

    // Assert
    assert_eq!(exists.canonical, "exists");
    assert_eq!(exists.snapshot, None);
    assert_eq!(
        value.snapshot.as_deref(),
        Some("defineConfig({\n  plugins: [react()],\n  server: { port: 3000 },\n})")
    );
    assert_eq!(
        sig.snapshot.as_deref(),
        Some("export default defineConfig({\n  plugins: [react()],\n  server: { port: 3000 },\n})")
    );
    assert_eq!(body.snapshot, sig.snapshot);
    assert_eq!(
        deps.canonical,
        "call:@vitejs/plugin-react.default\ncall:vite.defineConfig\nimport:@vitejs/plugin-react.default\nimport:vite.defineConfig"
    );
}

#[test]
fn test_js_ts_default_callable_exports_end_to_end() {
    // Arrange
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("App.tsx"),
        "export default function App() {\n  return <main>Hello</main>;\n}\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("handler.ts"),
        "export default (x: number): number => {\n  return x + 1;\n};\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("handler_v2.ts"),
        "export default (x: number): number => {\n  return x + 2;\n};\n",
    )
    .unwrap();
    let mut reg = ExtractorRegistry::new();

    // Act
    let app_name = reg
        .extract(dir.path(), "App.tsx", Some("App"), SliceKind::Signature)
        .unwrap();
    let app_def = reg
        .extract(dir.path(), "App.tsx", Some("default"), SliceKind::Signature)
        .unwrap();
    let app_val_err = reg
        .extract(dir.path(), "App.tsx", Some("default"), SliceKind::Value)
        .unwrap_err();
    let arrow_sig_1 = reg
        .extract(
            dir.path(),
            "handler.ts",
            Some("default"),
            SliceKind::Signature,
        )
        .unwrap();
    let arrow_sig_2 = reg
        .extract(
            dir.path(),
            "handler_v2.ts",
            Some("default"),
            SliceKind::Signature,
        )
        .unwrap();
    let arrow_body_1 = reg
        .extract(dir.path(), "handler.ts", Some("default"), SliceKind::Body)
        .unwrap();
    let arrow_body_2 = reg
        .extract(
            dir.path(),
            "handler_v2.ts",
            Some("default"),
            SliceKind::Body,
        )
        .unwrap();

    // Assert
    assert_eq!(app_name.sig, app_def.sig);
    assert_eq!(
        app_def.snapshot.as_deref(),
        Some("export default function App()")
    );
    assert!(matches!(
        app_val_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::UnsupportedSlice,
            ..
        }
    ));
    assert_eq!(arrow_sig_1.sig, arrow_sig_2.sig);
    assert_ne!(arrow_body_1.sig, arrow_body_2.sig);
}

#[test]
fn test_js_ts_default_clause_exports_end_to_end() {
    // Arrange
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("reexport.ts"),
        "import { helper } from './helper';\nconst other = 1;\nexport { helper as default, other };\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("reexport_extra.ts"),
        "import { helper } from './helper';\nconst other = 1;\nconst extra = 2;\nexport { helper as default, other, extra };\n",
    )
    .unwrap();
    let mut reg = ExtractorRegistry::new();

    // Act
    let reexp_1 = reg
        .extract(dir.path(), "reexport.ts", Some("default"), SliceKind::Body)
        .unwrap();
    let reexp_2 = reg
        .extract(
            dir.path(),
            "reexport_extra.ts",
            Some("default"),
            SliceKind::Body,
        )
        .unwrap();
    let reexp_deps = reg
        .extract(dir.path(), "reexport.ts", Some("default"), SliceKind::Deps)
        .unwrap();

    // Assert
    assert_eq!(reexp_1.sig, reexp_2.sig);
    assert_eq!(
        reexp_1.snapshot.as_deref(),
        Some("export helper as default")
    );
    assert_eq!(reexp_deps.canonical, "import:./helper.helper");
}

#[test]
fn test_js_ts_default_reexport_deps_sibling_isolation_type_toggle_and_wrapped_callable() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let r1 = dir.path().join("r1.ts");
    let r2 = dir.path().join("r2.ts");
    let r3 = dir.path().join("r3.ts");
    let t1 = dir.path().join("t1.ts");
    let t2 = dir.path().join("t2.ts");
    let wrapped = dir.path().join("wrapped.ts");
    fs::write(&r1, "export { default, bar } from './old';\n").unwrap();
    fs::write(&r2, "export { default, baz } from './old';\n").unwrap();
    fs::write(&r3, "export { default, bar } from './new';\n").unwrap();
    fs::write(&t1, "type Foo = string;\nexport type { Foo as default };\n").unwrap();
    fs::write(&t2, "const Foo = 'x';\nexport { Foo as default };\n").unwrap();
    fs::write(
        &wrapped,
        "type Fn = (x: number) => number;\nexport default ((x: number) => x + 1) satisfies Fn;\n",
    )
    .unwrap();
    let mut reg = ExtractorRegistry::new();

    // Act
    let b1 = reg
        .extract(dir.path(), "r1.ts", Some("default"), SliceKind::Body)
        .unwrap();
    let b2 = reg
        .extract(dir.path(), "r2.ts", Some("default"), SliceKind::Body)
        .unwrap();
    let b3 = reg
        .extract(dir.path(), "r3.ts", Some("default"), SliceKind::Body)
        .unwrap();
    let d1 = reg
        .extract(dir.path(), "r1.ts", Some("default"), SliceKind::Deps)
        .unwrap();
    let d3 = reg
        .extract(dir.path(), "r3.ts", Some("default"), SliceKind::Deps)
        .unwrap();
    let ty1 = reg
        .extract(dir.path(), "t1.ts", Some("default"), SliceKind::Body)
        .unwrap();
    let ty2 = reg
        .extract(dir.path(), "t2.ts", Some("default"), SliceKind::Body)
        .unwrap();
    let wrapped_val = reg
        .extract(dir.path(), "wrapped.ts", Some("default"), SliceKind::Value)
        .unwrap_err();
    let wrapped_sig = reg
        .extract(
            dir.path(),
            "wrapped.ts",
            Some("default"),
            SliceKind::Signature,
        )
        .unwrap();

    // Assert
    assert_eq!(b1.sig, b2.sig);
    assert_ne!(b1.sig, b3.sig);
    assert_eq!(b1.snapshot.as_deref(), Some("export default from './old'"));
    assert_eq!(d1.canonical, "import:./old.default");
    assert_eq!(d3.canonical, "import:./new.default");
    assert_ne!(ty1.sig, ty2.sig);
    assert_eq!(ty1.snapshot.as_deref(), Some("export type Foo as default"));
    assert!(matches!(
        wrapped_val,
        ClaimLockError::TargetResolution {
            kind: IssueKind::UnsupportedSlice,
            ..
        }
    ));
    assert!(
        wrapped_sig
            .snapshot
            .as_deref()
            .unwrap()
            .contains("export default")
    );
}

#[test]
fn test_js_ts_import_amplification_bounded_by_import_budget() {
    // Arrange: 100 KB module specifier fanned out across 1,000 named imports
    let long_mod = "m".repeat(100_000);
    let names = (0..1_000)
        .map(|i| format!("x{i}"))
        .collect::<Vec<_>>()
        .join(", ");
    let src = format!("import {{ {names} }} from \"{long_mod}\";\n");
    let tree = parse_source(LanguageId::TypeScript, &src).unwrap();

    // Act
    let (map, all) = extract_imports(LanguageId::TypeScript, tree.root_node(), src.as_bytes());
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
fn test_js_ts_export_decorators_and_inline_prefixes_share_arc_across_declarators() {
    // Arrange: 2,000 `@d` decorators attached to a 2,000-declarator `export const` statement
    let mut src = "@d\n".repeat(2_000);
    src.push_str("export const ");
    for i in 0..2_000 {
        if i > 0 {
            src.push_str(", ");
        }
        write!(src, "a{i} = {i}").unwrap();
    }
    src.push_str(";\n");
    let tree = parse_source(LanguageId::TypeScript, &src).unwrap();

    // Act
    let symbols =
        build_cached_symbol_index(LanguageId::TypeScript, tree.root_node(), src.as_bytes());

    // Assert
    let first = &symbols.get("a0").unwrap()[0];
    let last = &symbols.get("a1999").unwrap()[0];
    assert_eq!(first.prefix_nodes.len(), 2_000);
    assert_eq!(first.inline_prefix_nodes.len(), 2);
    assert!(Arc::ptr_eq(&first.prefix_nodes, &last.prefix_nodes));
    assert!(Arc::ptr_eq(
        &first.inline_prefix_nodes,
        &last.inline_prefix_nodes
    ));
}

#[test]
fn test_js_ts_es2022_quoted_import_specifiers_normalize_quotes_and_match_default() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let f_def = dir.path().join("def.ts");
    let f_dbl = dir.path().join("dbl.ts");
    let f_sgl = dir.path().join("sgl.ts");
    let f_dash_dbl = dir.path().join("dash_dbl.ts");
    let f_dash_sgl = dir.path().join("dash_sgl.ts");
    fs::write(
        &f_def,
        "import d from \"./mod\";\nexport function f() { return d(); }\n",
    )
    .unwrap();
    fs::write(
        &f_dbl,
        "import { \"default\" as d } from \"./mod\";\nexport function f() { return d(); }\n",
    )
    .unwrap();
    fs::write(
        &f_sgl,
        "import { 'default' as d } from './mod';\nexport function f() { return d(); }\n",
    )
    .unwrap();
    fs::write(
        &f_dash_dbl,
        "import { \"foo-bar\" as fb } from \"./mod\";\nexport function f() { return fb(); }\n",
    )
    .unwrap();
    fs::write(
        &f_dash_sgl,
        "import { 'foo-bar' as fb } from './mod';\nexport function f() { return fb(); }\n",
    )
    .unwrap();
    let mut reg = ExtractorRegistry::new();

    // Act
    let d_def = reg
        .extract(dir.path(), "def.ts", Some("f"), SliceKind::Deps)
        .unwrap();
    let d_dbl = reg
        .extract(dir.path(), "dbl.ts", Some("f"), SliceKind::Deps)
        .unwrap();
    let d_sgl = reg
        .extract(dir.path(), "sgl.ts", Some("f"), SliceKind::Deps)
        .unwrap();
    let dash_dbl = reg
        .extract(dir.path(), "dash_dbl.ts", Some("f"), SliceKind::Deps)
        .unwrap();
    let dash_sgl = reg
        .extract(dir.path(), "dash_sgl.ts", Some("f"), SliceKind::Deps)
        .unwrap();

    // Assert
    assert_eq!(d_def.canonical, "call:./mod.default\nimport:./mod.default");
    assert_eq!(d_def.sig, d_dbl.sig);
    assert_eq!(d_def.sig, d_sgl.sig);
    assert_eq!(
        dash_dbl.canonical,
        "call:./mod.foo-bar\nimport:./mod.foo-bar"
    );
    assert_eq!(dash_dbl.sig, dash_sgl.sig);
}

#[test]
fn test_ts_overloaded_functions_signature_body_and_deps() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let header = "import type { Alpha, Beta } from './types';\nexport function parse(x: Alpha): number;\n// comment\nexport function parse(x: Beta): string;\n";
    fs::write(
        dir.path().join("a.ts"),
        format!(
            "{header}export function parse(x: Alpha | Beta): number | string {{ return 1; }}\n"
        ),
    )
    .unwrap();
    fs::write(
        dir.path().join("b.ts"),
        format!(
            "{header}export function parse(x: Alpha | Beta): number | string {{ return 2; }}\n"
        ),
    )
    .unwrap();
    fs::write(
        dir.path().join("c.ts"),
        "import type { Alpha, Beta } from './types';\nexport function parse(x: Alpha): boolean;\nexport function parse(x: Beta): string;\nexport function parse(x: Alpha | Beta): number | string { return 1; }\n",
    )
    .unwrap();
    let mut reg = ExtractorRegistry::new();

    // Act
    let sig_a = reg
        .extract(dir.path(), "a.ts", Some("parse"), SliceKind::Signature)
        .unwrap();
    let body_a = reg
        .extract(dir.path(), "a.ts", Some("parse"), SliceKind::Body)
        .unwrap();
    let deps_a = reg
        .extract(dir.path(), "a.ts", Some("parse"), SliceKind::Deps)
        .unwrap();
    let sig_b = reg
        .extract(dir.path(), "b.ts", Some("parse"), SliceKind::Signature)
        .unwrap();
    let body_b = reg
        .extract(dir.path(), "b.ts", Some("parse"), SliceKind::Body)
        .unwrap();
    let sig_c = reg
        .extract(dir.path(), "c.ts", Some("parse"), SliceKind::Signature)
        .unwrap();

    // Assert
    assert_eq!(sig_a.sig, sig_b.sig);
    assert_ne!(body_a.sig, body_b.sig);
    assert_ne!(sig_a.sig, sig_c.sig);
    assert!(deps_a.canonical.contains("import:./types.Alpha"));
    assert!(deps_a.canonical.contains("import:./types.Beta"));
    assert!(
        sig_a
            .snapshot
            .as_deref()
            .unwrap()
            .contains("export function parse(x: Alpha): number;")
    );
}

#[test]
fn test_ts_overloaded_class_and_interface_methods() {
    // Arrange
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("members.ts"),
        concat!(
            "export class Parser {\n",
            "  decode(x: string): number;\n",
            "  decode(x: number): string;\n",
            "  decode(x: string | number): number | string { return 1; }\n",
            "}\n",
            "export interface Codec {\n",
            "  encode(x: string): string;\n",
            "  encode(x: number): Uint8Array;\n",
            "}\n",
        ),
    )
    .unwrap();
    let mut reg = ExtractorRegistry::new();

    // Act
    let method_sig = reg
        .extract(
            dir.path(),
            "members.ts",
            Some("Parser.decode"),
            SliceKind::Signature,
        )
        .unwrap();
    let iface_sig = reg
        .extract(
            dir.path(),
            "members.ts",
            Some("Codec.encode"),
            SliceKind::Signature,
        )
        .unwrap();

    // Assert
    let method_text = method_sig.snapshot.as_deref().unwrap();
    assert!(method_text.contains("decode(x: string): number"));
    assert!(method_text.contains("decode(x: number): string"));
    let iface_text = iface_sig.snapshot.as_deref().unwrap();
    assert!(iface_text.contains("encode(x: string): string"));
    assert!(iface_text.contains("encode(x: number): Uint8Array"));
}

#[test]
fn test_ts_ambient_declare_functions_and_overloaded_dts_members() {
    // Arrange
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("ambient.d.ts"),
        concat!(
            "declare function single(x: string): number;\n",
            "export declare function multi(x: string): number;\n",
            "export declare function multi(x: number): string;\n",
            "export declare class AmbientSvc {\n",
            "  run(x: string): void;\n",
            "  run(x: number): void;\n",
            "}\n",
        ),
    )
    .unwrap();
    let mut reg = ExtractorRegistry::new();

    // Act
    let single_decl = reg
        .extract(
            dir.path(),
            "ambient.d.ts",
            Some("single"),
            SliceKind::Signature,
        )
        .unwrap();
    let multi_decl = reg
        .extract(
            dir.path(),
            "ambient.d.ts",
            Some("multi"),
            SliceKind::Signature,
        )
        .unwrap();
    let ambient_method = reg
        .extract(
            dir.path(),
            "ambient.d.ts",
            Some("AmbientSvc.run"),
            SliceKind::Signature,
        )
        .unwrap();

    // Assert
    assert_eq!(
        single_decl.snapshot.as_deref(),
        Some("declare function single(x: string): number;")
    );
    assert!(
        multi_decl
            .snapshot
            .as_deref()
            .unwrap()
            .contains("export declare function multi(x: number): string;")
    );
    let ambient_text = ambient_method.snapshot.as_deref().unwrap();
    assert!(ambient_text.contains("run(x: string): void"));
    assert!(ambient_text.contains("run(x: number): void"));
}

#[test]
fn test_js_ts_module_level_rebindings_trigger_ambiguous_target() {
    // Arrange
    let cases = [
        ("export let TIMEOUT = 30;\nTIMEOUT = 0;\n", "TIMEOUT"),
        ("let TIMEOUT = 30;\nTIMEOUT += 10;\n", "TIMEOUT"),
        ("let TIMEOUT = 30;\nTIMEOUT++;\n", "TIMEOUT"),
        ("let TIMEOUT = 30;\n[TIMEOUT] = [0];\n", "TIMEOUT"),
        (
            "let TIMEOUT = 30;\n({ TIMEOUT } = { TIMEOUT: 0 });\n",
            "TIMEOUT",
        ),
    ];

    // Act & Assert: rebound symbols produce >1 matches; undeclared globals are NOT indexed
    for (src, sym) in cases {
        let tree = parse_source(LanguageId::TypeScript, src).unwrap();
        let index =
            build_cached_symbol_index(LanguageId::TypeScript, tree.root_node(), src.as_bytes());
        let matches = index.get(sym).unwrap();
        assert!(
            matches.len() > 1,
            "expected rebinding to mark {sym:?} ambiguous in {src:?}, got {} match(es)",
            matches.len()
        );
    }

    let undeclared_src = "globalVar = 1;\nexport const OK = 2;\n";
    let tree = parse_source(LanguageId::TypeScript, undeclared_src).unwrap();
    let index = build_cached_symbol_index(
        LanguageId::TypeScript,
        tree.root_node(),
        undeclared_src.as_bytes(),
    );
    assert!(index.get("globalVar").is_none());
    assert_eq!(index.get("OK").unwrap().len(), 1);
}

#[test]
fn test_js_ts_control_flow_expression_default_live_binding_and_deep_sibling_rebindings() {
    // Arrange: control flow, hoisted var, expression assignments, destructured var, initializer
    // assignment, export default live-binding mutation, and deep-sibling depth-cap bypass
    let deep_parens = format!("{}{}{}", "(".repeat(270), "1", ")".repeat(270));
    let deep_case = format!("let TIMEOUT = 30;\n(TIMEOUT = 0, {deep_parens});\n");
    let cases = [
        ("let TIMEOUT = 30;\nif (true) { TIMEOUT = 0; }\n", "TIMEOUT"),
        (
            "var TIMEOUT = 30;\nif (true) { var TIMEOUT = 0; }\n",
            "TIMEOUT",
        ),
        ("let TIMEOUT = 30;\n{ TIMEOUT = 0; }\n", "TIMEOUT"),
        (
            "let TIMEOUT = 30;\ntry { TIMEOUT = 0; } catch {} \n",
            "TIMEOUT",
        ),
        ("let TIMEOUT = 30;\nfor (TIMEOUT of [0]) {}\n", "TIMEOUT"),
        ("let TIMEOUT = 30;\ntrue && (TIMEOUT = 0);\n", "TIMEOUT"),
        ("let TIMEOUT = 30;\ntrue ? (TIMEOUT = 0) : 0;\n", "TIMEOUT"),
        ("let TIMEOUT = 30;\nvoid (TIMEOUT = 0);\n", "TIMEOUT"),
        ("let TIMEOUT = 30;\nBoolean(TIMEOUT = 0);\n", "TIMEOUT"),
        (
            "let TIMEOUT = 30;\nexport default (TIMEOUT = 0);\n",
            "TIMEOUT",
        ),
        ("var TIMEOUT = 30;\nvar [TIMEOUT] = [0];\n", "TIMEOUT"),
        (
            "var TIMEOUT = 30;\nvar { TIMEOUT } = { TIMEOUT: 0 };\n",
            "TIMEOUT",
        ),
        ("let TIMEOUT = 30;\nconst _ = (TIMEOUT = 0);\n", "TIMEOUT"),
        (
            "export default function foo() { return 1; }\nfoo = () => 2;\n",
            "default",
        ),
        (
            "let foo = 1;\nexport { foo as default };\nfoo = 2;\n",
            "default",
        ),
        (deep_case.as_str(), "TIMEOUT"),
    ];

    // Act & Assert: every case flags the target symbol ambiguous (>1 match)
    for (src, sym) in cases {
        let tree = parse_source(LanguageId::TypeScript, src).unwrap();
        let index =
            build_cached_symbol_index(LanguageId::TypeScript, tree.root_node(), src.as_bytes());
        let matches = index.get(sym).unwrap();
        assert!(
            matches.len() > 1,
            "expected rebinding to mark {sym:?} ambiguous in {src:?}, got {} match(es)",
            matches.len()
        );
    }

    // Lexical block-scoped `for (const TIMEOUT of [0])` must NOT spuriously mark module `TIMEOUT`
    let safe_src = "export const TIMEOUT = 30;\nfor (const TIMEOUT of [0]) {}\n";
    let safe_tree = parse_source(LanguageId::TypeScript, safe_src).unwrap();
    let safe_idx = build_cached_symbol_index(
        LanguageId::TypeScript,
        safe_tree.root_node(),
        safe_src.as_bytes(),
    );
    assert_eq!(safe_idx.get("TIMEOUT").unwrap().len(), 1);
}

#[test]
fn test_js_ts_load_time_rebindings_and_namespace_declare_module_isolation() {
    // Arrange (M9)
    let src = concat!(
        "export let count = 1;\n",
        "count! = 99;\n",
        "export let count2 = 1;\n",
        "(count2 as any) = 99;\n",
        "export let count3 = 1;\n",
        "const C = class { static { count3 = 99; } };\n",
        "export let count4 = 1;\n",
        "export enum E { A = (count4 = 99) }\n",
        "export let count5 = 1;\n",
        "if (true) { const { a = (count5 = 99) } = {} as any; }\n",
        "export class Service { static TIMEOUT = 5; }\n",
        "Service.TIMEOUT = 0;\n",
        "export function ok() { return 1; }\n",
        "namespace NS { export function ok() { return 2; } }\n",
        "export const x = 1;\n",
        "declare module \"other-pkg\" { var x: string; }\n",
    );
    let tree = parse_source(LanguageId::TypeScript, src).unwrap();

    // Act
    let index = build_cached_symbol_index(LanguageId::TypeScript, tree.root_node(), src.as_bytes());

    // Assert: load-time mutations mark targets ambiguous; namespace & declare module do not
    for sym in [
        "count",
        "count2",
        "count3",
        "count4",
        "count5",
        "Service.TIMEOUT",
    ] {
        assert!(
            index.get(sym).unwrap().len() > 1,
            "expected {sym} to be marked ambiguous by load-time mutation"
        );
    }
    assert_eq!(index.get("ok").unwrap().len(), 1);
    assert_eq!(index.get("x").unwrap().len(), 1);
}

#[test]
fn test_js_default_export_clause_mirrors_duplicate_var_and_fn_decls_as_ambiguous() {
    // Arrange (Pass 37 #35): duplicate `var` / `function` exported via `export { x as default }`
    let cases = [
        "var x = 1;\nvar x = 2;\nexport { x as default };\n",
        "function f() { return 1; }\nfunction f() { return 2; }\nexport { f as default };\n",
    ];
    let dir = TempDir::new().unwrap();
    let mut reg = ExtractorRegistry::new();

    for (idx, src) in cases.iter().enumerate() {
        let tree = parse_source(LanguageId::JavaScript, src).unwrap();
        let index =
            build_cached_symbol_index(LanguageId::JavaScript, tree.root_node(), src.as_bytes());
        assert!(
            index.get("default").unwrap().len() > 1,
            "case {idx}: expected duplicate default export matches"
        );

        let name = format!("dup_{idx}.js");
        fs::write(dir.path().join(&name), src).unwrap();
        let err = reg
            .extract(dir.path(), &name, Some("default"), SliceKind::Body)
            .unwrap_err();
        assert!(
            matches!(
                err,
                ClaimLockError::TargetResolution {
                    kind: IssueKind::AmbiguousTarget,
                    ..
                }
            ),
            "case {idx}: expected AmbiguousTarget, got {err:?}"
        );
    }
}

#[test]
fn test_ts_leading_decorator_on_export_class_records_load_time_rebinding() {
    // Arrange (Pass 38 #7): `@dec(x = 2) export class C {}` executes at load time
    for src in [
        "export let x = 1;\nfunction dec(_t: any) {}\n@dec(x = 2)\nexport class C {}\n",
        "export let x = 1;\nfunction dec(_t: any) {}\n@dec(x = 2)\nexport default class C {}\n",
        "export let x = 1;\nfunction dec(_t: any) {}\n@dec(x = 2)\nexport abstract class C {}\n",
    ] {
        let tree = parse_source(LanguageId::TypeScript, src).unwrap();
        let index =
            build_cached_symbol_index(LanguageId::TypeScript, tree.root_node(), src.as_bytes());
        assert!(
            index.get("x").unwrap().len() > 1,
            "leading export class decorator missed load-time rebinding in:\n{src}"
        );
    }
}

#[test]
fn test_js_top_level_labeled_function_marks_ambiguous() {
    // Arrange (#37)
    let dir = TempDir::new().unwrap();
    let src = "function targetFn() { return 1; }\nlbl: function targetFn() { return 2; }\n";
    fs::write(dir.path().join("app.js"), src).unwrap();

    // Act
    let err = ExtractorRegistry::new()
        .extract(dir.path(), "app.js", Some("targetFn"), SliceKind::Body)
        .unwrap_err();

    // Assert
    assert!(matches!(
        err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::AmbiguousTarget,
            ..
        }
    ));
}

#[test]
fn test_ts_abstract_method_signature_overloads_group_cleanly() {
    // Arrange (#39)
    let dir = TempDir::new().unwrap();
    let src = concat!(
        "export abstract class AbsBase {\n",
        "    abstract load(id: number): number;\n",
        "    abstract load(id: string): string;\n",
        "    abstract ping(): void;\n",
        "}\n",
    );
    fs::write(dir.path().join("abs.ts"), src).unwrap();

    // Act
    let sig = ExtractorRegistry::new()
        .extract(
            dir.path(),
            "abs.ts",
            Some("AbsBase.load"),
            SliceKind::Signature,
        )
        .unwrap();

    // Assert
    assert!(
        sig.canonical.contains("(predefined_type number"),
        "{}",
        sig.canonical
    );
    assert!(
        sig.canonical.contains("(predefined_type string"),
        "{}",
        sig.canonical
    );
}

#[test]
fn test_ts_angle_bracket_type_assertion_callable_matches_as_expression() {
    // Arrange (#41.2)
    let dir = TempDir::new().unwrap();
    let src = "type Fn = () => number;\nexport const fnAssert = <Fn>(() => 1);\n";
    fs::write(dir.path().join("cast.ts"), src).unwrap();
    let mut reg = ExtractorRegistry::new();

    // Act
    let sig = reg
        .extract(
            dir.path(),
            "cast.ts",
            Some("fnAssert"),
            SliceKind::Signature,
        )
        .unwrap();
    let val_err = reg
        .extract(dir.path(), "cast.ts", Some("fnAssert"), SliceKind::Value)
        .unwrap_err();

    // Assert
    assert!(sig.canonical.contains("< Fn >"), "{}", sig.canonical);
    assert!(!sig.canonical.contains('1'), "{}", sig.canonical);
    assert!(matches!(
        val_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::UnsupportedSlice,
            ..
        }
    ));
}

#[test]
fn test_js_ts_es2020_namespace_export_as_default_supports_all_slices() {
    // Arrange (#16)
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("def_a.mjs"),
        "export * as default from './mod.mjs';\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("def_b.mjs"),
        "export * as default from './other.mjs';\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("def_quoted.ts"),
        "export * as \"default\" from './mod.mjs';\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("named_ns.ts"),
        "export * as ns from './mod.mjs';\n",
    )
    .unwrap();
    let mut reg = ExtractorRegistry::new();

    // Act
    let mut ext = |file, slice| reg.extract(dir.path(), file, Some("default"), slice);
    let exists = ext("def_a.mjs", SliceKind::Exists).unwrap();
    let val_err = ext("def_a.mjs", SliceKind::Value).unwrap_err();
    let sig_a = ext("def_a.mjs", SliceKind::Signature).unwrap();
    let sig_b = ext("def_b.mjs", SliceKind::Signature).unwrap();
    let body_a = ext("def_a.mjs", SliceKind::Body).unwrap();
    let body_b = ext("def_b.mjs", SliceKind::Body).unwrap();
    let deps_a = ext("def_a.mjs", SliceKind::Deps).unwrap();
    let deps_q = ext("def_quoted.ts", SliceKind::Deps).unwrap();
    let named_missing = ext("named_ns.ts", SliceKind::Exists).unwrap_err();

    // Assert
    assert_eq!(exists.canonical, "exists");
    assert!(matches!(
        val_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::UnsupportedSlice,
            ..
        }
    ));
    assert_eq!(
        sig_a.snapshot.as_deref(),
        Some("export * as default from './mod.mjs'")
    );
    assert_ne!(sig_a.sig, sig_b.sig);
    assert_ne!(body_a.sig, body_b.sig);
    assert_eq!(deps_a.canonical, "import:./mod.mjs");
    assert_eq!(deps_q.canonical, "import:./mod.mjs");
    assert!(matches!(
        named_missing,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ..
        }
    ));
}

#[test]
fn test_js_ts_pass41_unicode_escaped_default_export_names_indexed_and_deps_decoded() {
    // Arrange (Pass 41 #14)
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("ns_u4.mjs"),
        "export * as \"\\u0064efault\" from './m';\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("ns_ubrace.mjs"),
        "export * as \"\\u{64}efault\" from './m';\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("clause_alias.mjs"),
        "export { a as \"\\u0064efault\" } from './m';\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("clause_reexport.mjs"),
        "export { \"\\u0064efault\" } from './m';\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("renamed_out.mjs"),
        "export { \"\\u0064efault\" as other } from './m';\n",
    )
    .unwrap();
    let mut reg = ExtractorRegistry::new();

    // Act & Assert
    for (file, expected_dep) in [
        ("ns_u4.mjs", "import:./m"),
        ("ns_ubrace.mjs", "import:./m"),
        ("clause_alias.mjs", "import:./m.a"),
        ("clause_reexport.mjs", "import:./m.default"),
    ] {
        let exists = reg
            .extract(dir.path(), file, Some("default"), SliceKind::Exists)
            .unwrap();
        let deps = reg
            .extract(dir.path(), file, Some("default"), SliceKind::Deps)
            .unwrap();
        assert_eq!(exists.canonical, "exists", "{file}");
        assert_eq!(deps.canonical, expected_dep, "{file}");
    }
    let renamed_err = reg
        .extract(
            dir.path(),
            "renamed_out.mjs",
            Some("default"),
            SliceKind::Exists,
        )
        .unwrap_err();
    assert!(matches!(
        renamed_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ..
        }
    ));
    let renamed_file_deps = reg
        .extract(dir.path(), "renamed_out.mjs", None, SliceKind::Deps)
        .unwrap();
    assert_eq!(renamed_file_deps.canonical, "import:./m.default");
}

#[test]
fn test_js_ts_pass42_static_this_subscript_and_delete_ambiguous() {
    let dir = TempDir::new().unwrap();
    let mut reg = ExtractorRegistry::new();

    let ambig_cases = [
        (
            "static_this_dot.ts",
            "export class C { static x = 1; static { this.x = 2; } }\n",
            "C.x",
        ),
        (
            "static_this_sub.ts",
            "export class C { static x = 1; static { this[\"x\"] = 2; } }\n",
            "C.x",
        ),
        (
            "static_field_this.ts",
            "export class C { static x = 1; static y = (this.x = 2); }\n",
            "C.x",
        ),
        (
            "sub_double.js",
            "class C { static x = 1; }\nC[\"x\"] = 2;\n",
            "C.x",
        ),
        (
            "sub_template.js",
            "class C { static x = 1; }\nC[`x`] = 2;\n",
            "C.x",
        ),
        (
            "delete_dot.js",
            "class C { static x = 1; }\ndelete C.x;\n",
            "C.x",
        ),
        (
            "delete_sub.js",
            "class C { static x = 1; }\ndelete C[\"x\"];\n",
            "C.x",
        ),
        (
            "static_delete_this.ts",
            "export class C { static x = 1; static { delete this.x; } }\n",
            "C.x",
        ),
        (
            "inner_let_c_still_this.ts",
            "export class C { static x = 1; static { let C = { x: 0 }; this.x = 2; } }\n",
            "C.x",
        ),
        (
            "default_anon_this.js",
            "export default class { static x = 1; static { this.x = 2; } }\n",
            "default.x",
        ),
    ];
    for (file, src, sel) in ambig_cases {
        fs::write(dir.path().join(file), src).unwrap();
        let err = reg
            .extract(dir.path(), file, Some(sel), SliceKind::Body)
            .unwrap_err();
        assert!(
            matches!(
                err,
                ClaimLockError::TargetResolution {
                    kind: IssueKind::AmbiguousTarget,
                    ..
                }
            ),
            "{file} ({sel}): expected AmbiguousTarget, got {err:?}"
        );
    }
}

#[test]
fn test_js_ts_pass42_block_and_static_var_shadows_do_not_trigger_ambiguous() {
    let dir = TempDir::new().unwrap();
    let mut reg = ExtractorRegistry::new();

    let safe_src = r#"
export let i = 10;
export let x = 10;
export let err = "ok";
export const sv = 10;
export class C {
    static x = 1;
    static {
        var sv = 2;
        sv = 3;
        let C = { x: 0 };
        C.x = 2;
    }
}
for (let i = 0; i < 3; i++) {
    i = 1;
}
{
    let x = 2;
    x = 3;
}
try {
    doWork();
} catch (err) {
    err = "bad";
}
{
    let C = { x: 0 };
    C.x = 2;
}
"#;
    fs::write(dir.path().join("safe_shadows.ts"), safe_src).unwrap();
    for sel in ["i", "x", "err", "sv", "C.x"] {
        reg.extract(dir.path(), "safe_shadows.ts", Some(sel), SliceKind::Body)
            .unwrap_or_else(|e| panic!("unexpected error on {sel}: {e:?}"));
    }
}

#[test]
fn test_js_ts_pass42_top_level_using_and_await_using_declarations() {
    let dir = TempDir::new().unwrap();
    let mut reg = ExtractorRegistry::new();
    let src = r"
using res = getRes();
await using res2 = getRes2();
export using expRes = getExp();
using a = getA(), b = getB();
{ using scoped = getScoped(); }
";

    for file in ["res.js", "res.ts"] {
        fs::write(dir.path().join(file), src).unwrap();
        let expected_vals = [
            ("res", "(call_expression getRes (arguments ( ) ) )"),
            ("res2", "(call_expression getRes2 (arguments ( ) ) )"),
            ("expRes", "(call_expression getExp (arguments ( ) ) )"),
            ("a", "(call_expression getA (arguments ( ) ) )"),
            ("b", "(call_expression getB (arguments ( ) ) )"),
        ];
        for (sel, want) in expected_vals {
            assert_eq!(
                reg.extract(dir.path(), file, Some(sel), SliceKind::Value)
                    .unwrap()
                    .canonical,
                want,
                "{file}#{sel} Value"
            );
        }
        let res_body = reg
            .extract(dir.path(), file, Some("res"), SliceKind::Body)
            .unwrap()
            .canonical;
        assert!(
            res_body.contains("using") && res_body.contains("getRes"),
            "{file}#res Body: {res_body:?}"
        );
        let await_body = reg
            .extract(dir.path(), file, Some("res2"), SliceKind::Body)
            .unwrap()
            .canonical;
        assert!(
            await_body.contains("await")
                && await_body.contains("using")
                && await_body.contains("getRes2"),
            "{file}#res2 Body: {await_body:?}"
        );
        let scoped_err = reg
            .extract(dir.path(), file, Some("scoped"), SliceKind::Value)
            .unwrap_err();
        assert!(matches!(
            scoped_err,
            ClaimLockError::TargetResolution {
                kind: IssueKind::Broken,
                ..
            }
        ));
    }

    fs::write(
        dir.path().join("rebind_using.ts"),
        "using r = getRes();\nr = other();\n",
    )
    .unwrap();
    let rebind_err = reg
        .extract(dir.path(), "rebind_using.ts", Some("r"), SliceKind::Body)
        .unwrap_err();
    assert!(matches!(
        rebind_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::AmbiguousTarget,
            ..
        }
    ));
}

fn pass45_extract_slice(
    lang: LanguageId,
    src: &str,
    selector: Option<&str>,
    slice: SliceKind,
) -> Result<crate::models::EvidenceResult, ClaimLockError> {
    let tree = parse_source(lang, src).unwrap();
    let parsed = crate::extractors::treesitter::ParsedSource::new(lang, src.to_owned(), tree);
    let label = selector.unwrap_or("<file>");
    crate::extractors::treesitter::extract_from_tree_cached(&parsed, selector, slice, label)
}

fn pass45_assert_ambiguous(lang: LanguageId, src: &str, selector: &str, slice: SliceKind) {
    let err = pass45_extract_slice(lang, src, Some(selector), slice).unwrap_err();
    assert!(
        matches!(
            err,
            ClaimLockError::TargetResolution {
                kind: IssueKind::AmbiguousTarget,
                ..
            }
        ),
        "expected AmbiguousTarget for '{selector}', got: {err:?}"
    );
}

#[test]
fn test_js_ts_pass45_prototype_method_and_this_prototype_flag_ambiguous() {
    use crate::models::SliceKind;

    for case in [
        "export class C { m() {} }\nC.prototype.m = () => {};\n",
        "export class C { m() {} }\nC.prototype['m'] = () => {};\n",
        "export class C { m() {} }\ndelete C.prototype.m;\n",
        "export class C { m() {} static { this.prototype.m = () => {}; } }\n",
        "export class C { m() {} static init = (this.prototype.m = () => {}); }\n",
    ] {
        pass45_assert_ambiguous(LanguageId::TypeScript, case, "C.m", SliceKind::Body);
    }

    pass45_assert_ambiguous(
        LanguageId::JavaScript,
        "export default class { m() {} static { this.prototype.m = () => {}; } }\n",
        "default.m",
        SliceKind::Body,
    );

    // Block-shadowed inner class `C` must NOT trigger `AMBIGUOUS_TARGET` on outer `C.m`.
    let shadowed = "export class C { m() {} }\n{ class C { m() {} } C.prototype.m = () => {}; }\n";
    pass45_extract_slice(
        LanguageId::TypeScript,
        shadowed,
        Some("C.m"),
        SliceKind::Body,
    )
    .unwrap();
}

#[test]
fn test_js_ts_pass45_type_only_default_export_does_not_track_value_live_bindings() {
    use crate::models::SliceKind;

    let outer_type_kw = concat!(
        "type Foo = string;\n",
        "let Foo = 1;\n",
        "export type { Foo as default };\n",
        "Foo = 2;\n",
    );
    pass45_extract_slice(
        LanguageId::TypeScript,
        outer_type_kw,
        Some("default"),
        SliceKind::Signature,
    )
    .unwrap();

    let inner_type_kw = concat!(
        "type Bar = string;\n",
        "let Bar = 1;\n",
        "export { type Bar as default };\n",
        "Bar = 2;\n",
    );
    pass45_extract_slice(
        LanguageId::TypeScript,
        inner_type_kw,
        Some("default"),
        SliceKind::Signature,
    )
    .unwrap();

    let value_live = concat!(
        "export let Baz = 1;\n",
        "export { Baz as default };\n",
        "Baz = 2;\n",
    );
    pass45_assert_ambiguous(
        LanguageId::TypeScript,
        value_live,
        "default",
        SliceKind::Signature,
    );
}

#[test]
fn test_js_ts_pass45_param_decorator_rebindings_flagged_at_load_time() {
    use crate::models::SliceKind;

    let src = concat!(
        "export let y = 1;\n",
        "export let p = 0;\n",
        "export class C { m(@dec(y = 2, p = 3) p: number) {} }\n",
    );
    pass45_assert_ambiguous(LanguageId::TypeScript, src, "y", SliceKind::Value);
    pass45_assert_ambiguous(LanguageId::TypeScript, src, "p", SliceKind::Value);
}

#[test]
fn test_js_ts_pass45_string_named_class_enum_interface_members_unquoted() {
    use crate::models::SliceKind;

    let class_rebind =
        "export class C { static \"foo\" = 1; \"bar\"() { return 2; } }\nC.foo = 2;\n";
    pass45_assert_ambiguous(
        LanguageId::TypeScript,
        class_rebind,
        "C.foo",
        SliceKind::Value,
    );
    pass45_extract_slice(
        LanguageId::TypeScript,
        class_rebind,
        Some("C.bar"),
        SliceKind::Body,
    )
    .unwrap();

    let enum_rebind = "export enum E { \"A\" = 1, \"B\" }\nE.A = 2;\n";
    pass45_assert_ambiguous(LanguageId::TypeScript, enum_rebind, "E.A", SliceKind::Value);
    pass45_extract_slice(
        LanguageId::TypeScript,
        enum_rebind,
        Some("E.B"),
        SliceKind::Body,
    )
    .unwrap();

    let iface = "export interface I { \"prop\": number; \"method\"(x: string): void; }\n";
    pass45_extract_slice(
        LanguageId::TypeScript,
        iface,
        Some("I.prop"),
        SliceKind::Signature,
    )
    .unwrap();
    pass45_extract_slice(
        LanguageId::TypeScript,
        iface,
        Some("I.method"),
        SliceKind::Signature,
    )
    .unwrap();
}

#[test]
fn test_js_ts_pass45_destructured_default_export_distinguishes_rebindings() {
    use crate::models::SliceKind;

    for ok in [
        "const { a } = { a: 42 };\nexport { a as default };\n",
        "let { a } = { a: 42 };\nexport { a as default };\n",
        "const [b] = [42];\nexport { b as default };\n",
        "export { c as default };\nconst { c } = { c: 42 };\n",
    ] {
        pass45_extract_slice(
            LanguageId::JavaScript,
            ok,
            Some("default"),
            SliceKind::Signature,
        )
        .unwrap();
    }

    for ambig in [
        "let { a } = { a: 1 };\nexport { a as default };\na = 2;\n",
        "let { a } = { a: 1 };\n({ a } = { a: 2 });\nexport { a as default };\n",
        "var { a } = { a: 1 };\nvar { a } = { a: 2 };\nexport { a as default };\n",
        "var a = 1;\nvar { a } = { a: 2 };\nexport { a as default };\n",
        "const { a } = { a: 1 }, d = (a = 2);\nexport { a as default };\n",
    ] {
        pass45_assert_ambiguous(
            LanguageId::JavaScript,
            ambig,
            "default",
            SliceKind::Signature,
        );
    }
}

#[test]
fn test_js_ts_pass45_named_class_expr_and_block_enum_shadow_outer_bindings() {
    use crate::models::SliceKind;

    let class_expr_static = concat!(
        "export class Foo { static x = 1; }\n",
        "const Local = class Foo { static { Foo.x = 20; } };\n",
    );
    let ev = pass45_extract_slice(
        LanguageId::TypeScript,
        class_expr_static,
        Some("Foo.x"),
        SliceKind::Value,
    )
    .unwrap();
    assert_eq!(ev.canonical, "1");

    let class_expr_field = concat!(
        "export class Bar { static y = 1; }\n",
        "const L = class Bar { static z = (Bar.y = 20); };\n",
    );
    let ev_bar = pass45_extract_slice(
        LanguageId::TypeScript,
        class_expr_field,
        Some("Bar.y"),
        SliceKind::Value,
    )
    .unwrap();
    assert_eq!(ev_bar.canonical, "1");

    // Heritage expression evaluates in the outer scope, before class binding name takes effect.
    let heritage_outer = concat!(
        "export class Outer { static x = 1; }\n",
        "const L = class Outer extends (Outer.x = 2, Object) {};\n",
    );
    pass45_assert_ambiguous(
        LanguageId::TypeScript,
        heritage_outer,
        "Outer.x",
        SliceKind::Value,
    );

    let block_enum = concat!(
        "export enum Mode { A = 10 }\n",
        "{ enum Mode { A = 10 } Mode.A = 20; }\n",
    );
    let ev_enum = pass45_extract_slice(
        LanguageId::TypeScript,
        block_enum,
        Some("Mode.A"),
        SliceKind::Value,
    )
    .unwrap();
    assert_eq!(ev_enum.canonical, "10");

    pass45_assert_ambiguous(
        LanguageId::TypeScript,
        "export enum Mode { A = 10 }\nMode.A = 20;\n",
        "Mode.A",
        SliceKind::Value,
    );
}

#[test]
fn test_js_ts_pass45_block_fn_annex_b_respects_strict_esm_and_top_lexical() {
    use crate::models::SliceKind;

    for ok in [
        "let targetFn = () => 1;\nif (cond) { function targetFn() {} }\n",
        "const targetFn = () => 1;\nlbl: function targetFn() {}\n",
        "let targetFn = 1;\n{ function targetFn() {} targetFn = 2; }\n",
        "export function targetFn() {}\nif (cond) { function targetFn() {} targetFn = 2; }\n",
        "\"use strict\";\nfunction targetFn() {}\nif (cond) { function targetFn() {} targetFn = 2; }\n",
    ] {
        pass45_extract_slice(
            LanguageId::JavaScript,
            ok,
            Some("targetFn"),
            SliceKind::Body,
        )
        .unwrap();
    }

    for ambig in [
        "function targetFn() {}\nif (cond) { function targetFn() {} }\n",
        "function targetFn() {}\nlbl: function targetFn() {}\n",
    ] {
        pass45_assert_ambiguous(LanguageId::JavaScript, ambig, "targetFn", SliceKind::Body);
    }
}

#[test]
fn test_js_ts_pass46_simple_catch_annex_b_ambiguous_vs_destructuring_and_assign_locked() {
    use crate::models::SliceKind;

    // Simple-identifier catch (foo) allows Annex B block `function foo()` hoisting -> AMBIGUOUS_TARGET.
    let ambig_js = concat!(
        "function foo() { return 1; }\n",
        "try { throw 0; } catch (foo) { { function foo() { return 2; } } }\n",
    );
    pass45_assert_ambiguous(LanguageId::JavaScript, ambig_js, "foo", SliceKind::Body);

    // Destructuring catch ({ bar }) / ([baz]) prevents Annex B hoisting -> cleanly locked.
    for safe in [
        (
            "function bar() { return 1; }\ntry { throw { bar: 0 }; } catch ({ bar }) { { function bar() { return 2; } } }\n",
            "bar",
        ),
        (
            "function baz() { return 1; }\ntry { throw [0]; } catch ([baz]) { { function baz() { return 2; } } }\n",
            "baz",
        ),
        // Simple-identifier catch assignment `foo = 2` mutates catch binding -> cleanly locked.
        (
            "var foo = 1;\ntry { throw 0; } catch (foo) { foo = 2; }\n",
            "foo",
        ),
    ] {
        pass45_extract_slice(
            LanguageId::JavaScript,
            safe.0,
            Some(safe.1),
            SliceKind::Body,
        )
        .unwrap_or_else(|e| panic!("expected '{}' to stay cleanly locked, got {e:?}", safe.1));
    }
}

#[test]
fn test_ts_named_reexports_namespace_reexports_and_local_aliases() {
    // Arrange: barrel file with named re-exports, type re-exports, namespace re-export,
    // local aliased export, and a local function re-exported unaliased (must stay unambiguous).
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("index.ts"),
        concat!(
            "export type { BuiltinReporterName, Reporter as PublicReporter } from './reporters';\n",
            "export { defaultReporter } from './default';\n",
            "export * as Reporters from './reporters';\n",
            "function internalHelper() { return 1; }\n",
            "export { internalHelper as publicHelper };\n",
            "function localOnly() { return 2; }\n",
            "export { localOnly };\n",
        ),
    )
    .unwrap();
    let mut reg = ExtractorRegistry::new();

    // Act & Assert: named, aliased, type, and namespace re-exports resolve with source + deps
    let type_reexp = reg
        .extract(
            dir.path(),
            "index.ts",
            Some("BuiltinReporterName"),
            SliceKind::Signature,
        )
        .unwrap();
    assert!(
        type_reexp
            .snapshot
            .as_deref()
            .unwrap()
            .contains("./reporters")
    );
    let aliased_deps = reg
        .extract(
            dir.path(),
            "index.ts",
            Some("PublicReporter"),
            SliceKind::Deps,
        )
        .unwrap();
    assert_eq!(aliased_deps.canonical, "import:./reporters.Reporter");

    let value_reexp = reg
        .extract(
            dir.path(),
            "index.ts",
            Some("defaultReporter"),
            SliceKind::Exists,
        )
        .unwrap();
    assert_eq!(value_reexp.canonical, "exists");

    let ns_deps = reg
        .extract(dir.path(), "index.ts", Some("Reporters"), SliceKind::Deps)
        .unwrap();
    assert_eq!(ns_deps.canonical, "import:./reporters");

    let local_alias = reg
        .extract(
            dir.path(),
            "index.ts",
            Some("publicHelper"),
            SliceKind::Signature,
        )
        .unwrap();
    assert!(
        local_alias
            .snapshot
            .as_deref()
            .unwrap()
            .contains("internalHelper as publicHelper")
    );

    // Local unaliased `export { localOnly }` must not cause AMBIGUOUS_TARGET
    let local_only = reg
        .extract(dir.path(), "index.ts", Some("localOnly"), SliceKind::Body)
        .unwrap();
    assert!(local_only.snapshot.as_deref().unwrap().contains("return 2"));
}
