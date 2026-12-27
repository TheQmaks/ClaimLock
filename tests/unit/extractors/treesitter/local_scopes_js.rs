use crate::extractors::languages::{language_for_path, parse_source};
use crate::extractors::treesitter::{ParsedSource, extract_from_tree_cached};
use crate::models::SliceKind;

fn deps_of(path: &str, src: &str, selector: Option<&str>) -> String {
    let lang = language_for_path(path).unwrap();
    let tree = parse_source(lang, src).unwrap();
    let parsed = ParsedSource::new(lang, src.to_owned(), tree);
    extract_from_tree_cached(&parsed, selector, SliceKind::Deps, selector.unwrap_or(path))
        .unwrap()
        .canonical
}

#[test]
fn js_named_fn_class_expr_param_defaults_and_ts_using_generics_shadow_imports() {
    let js = "\
import { foo } from 'pkg';
export const f = function foo() { return foo(); };
export const g = function require() { return require('evil'); };
export const c = class foo { m() { return foo; } };
export function p(foo, b = foo()) { return b; }
";
    assert_eq!(deps_of("a.js", js, Some("f")), "call:foo");
    assert_eq!(deps_of("a.js", js, Some("g")), "call:require");
    assert!(!deps_of("a.js", js, None).contains("import:evil"));
    assert!(!deps_of("a.js", js, Some("c")).contains("import:pkg.foo"));
    assert_eq!(deps_of("a.js", js, Some("p")), "call:foo");

    let ts = "\
import { foo, T } from 'pkg';
export function useIt() { using foo = getRes(); return foo(); }
export function gen<T>(x: T): T { return x; }
export class Box<T> { get(x: T): T { return x; } }
";
    assert!(!deps_of("a.ts", ts, Some("useIt")).contains("import:pkg.foo"));
    assert!(!deps_of("a.ts", ts, Some("gen")).contains("import:pkg.T"));
    assert!(!deps_of("a.ts", ts, Some("Box.get")).contains("import:pkg.T"));
}

#[test]
fn js_for_var_in_and_top_level_var_overwrite() {
    let for_var = "\
import { foo } from 'pkg';
for (var require in {a:1}) {}
const x = require('evil');
export function f(obj) { for (var foo in obj) {} return foo(); }
";
    assert!(!deps_of("a.js", for_var, None).contains("import:evil"));
    assert_eq!(deps_of("a.js", for_var, Some("f")), "call:foo");

    let nested_for_var = "\
export function f(cond, obj) {
    if (cond) {
        for (var k in obj) {
            var m = require('mod');
        }
    }
    return m();
}
";
    let deps = deps_of("a.js", nested_for_var, Some("f"));
    assert!(deps.contains("call:mod"), "{deps}");
    assert!(deps.contains("import:mod"), "{deps}");

    let var_retained = "\
var x = require('mod-a');
var x = () => 1;
export function f() { return x(); }
";
    assert_eq!(
        deps_of("a.js", var_retained, Some("f")),
        "call:mod-a\nimport:mod-a"
    );
}

#[test]
fn js_top_level_require_symbol_template_string_bare_for_and_var_redecl() {
    // Arrange & Act & Assert (Pass 37 #5): locking top-level `const/let db = require(...)` emits import
    let top_req = "const db = require('./postgres');\nlet pool = require('./pg');\n";
    let db_deps = deps_of("t.js", top_req, Some("db"));
    let pool_deps = deps_of("t.js", top_req, Some("pool"));
    assert!(db_deps.contains("import:./postgres"), "{db_deps}");
    assert!(pool_deps.contains("import:./pg"), "{pool_deps}");

    // Pass 37 #6: template_string interpolation in whole-file (deps)
    let tmpl = "const msg = `${require('./secret').token}`;\n";
    assert!(
        deps_of("t.js", tmpl, None).contains("import:./secret"),
        "whole-file deps dropped template_string require"
    );

    // Pass 37 #17: bare `for (x of x)` and `for (require of [require('./secret')])` do NOT shadow
    let bare_for = concat!(
        "var x = require('./items');\n",
        "function f() { for (x of x) { x.run(); } }\n",
        "function g() { for (require of [require('./secret')]) {} }\n",
    );
    let f_deps = deps_of("t.js", bare_for, Some("f"));
    let g_deps = deps_of("t.js", bare_for, Some("g"));
    assert!(f_deps.contains("import:./items"), "{f_deps}");
    assert!(f_deps.contains("call:./items.run"), "{f_deps}");
    assert!(g_deps.contains("import:./secret"), "{g_deps}");

    // Pass 48 #29: root `var` redeclaration (`var [y] = require(...)`) retains prior `var y = require('./real')`;
    // Pass 47 #25: root `for (var z of/in ...)` keeps prior `require` because empty iterables skip assignment.
    let var_cases = concat!(
        "var x = require('./real');\n",
        "var x;\n",
        "function keepX() { return x.run(); }\n",
        "var y = require('./real');\n",
        "var [y] = require('./other');\n",
        "function retainedY() { return y.run(); }\n",
        "var z = require('./real');\n",
        "for (var z of []) {}\n",
        "function keptZ() { return z.run(); }\n",
    );
    let keep_x = deps_of("t.js", var_cases, Some("keepX"));
    let retained_y = deps_of("t.js", var_cases, Some("retainedY"));
    let kept_z = deps_of("t.js", var_cases, Some("keptZ"));
    assert!(keep_x.contains("import:./real"), "{keep_x}");
    assert!(keep_x.contains("call:./real.run"), "{keep_x}");
    assert!(retained_y.contains("import:./real"), "{retained_y}");
    assert!(retained_y.contains("call:./real.run"), "{retained_y}");
    assert!(kept_z.contains("import:./real"), "{kept_z}");
    assert!(kept_z.contains("call:./real.run"), "{kept_z}");
}

#[test]
fn ts_type_param_separation_using_multi_decl_forward_params_and_type_scopes() {
    // Arrange & Act & Assert (Pass 37 #7): `<T>` does NOT shadow runtime values, `@T` decorators, or `[K]` computed keys
    let ts_ns = concat!(
        "import { T, K, Foo } from './mod';\n",
        "export function translate<T>(x: T): T { T('hello'); return x; }\n",
        "@T\n",
        "export class LocalFoo<T> { [K]<K>(x: K): K { return x; } }\n",
        "export function paramTypeRef(Foo: Foo) { return Foo; }\n",
    );
    let tr = deps_of("t.ts", ts_ns, Some("translate"));
    let lf = deps_of("t.ts", ts_ns, Some("LocalFoo"));
    let pt = deps_of("t.ts", ts_ns, Some("paramTypeRef"));
    assert!(tr.contains("call:./mod.T"), "{tr}");
    assert!(tr.contains("import:./mod.T"), "{tr}");
    assert!(lf.contains("import:./mod.T"), "{lf}");
    assert!(lf.contains("import:./mod.K"), "{lf}");
    assert!(pt.contains("import:./mod.Foo"), "{pt}");

    // Pass 37 #19: TS multi-decl `using` / `await using`, `for (using ...)`, and destructured `using`
    let ts_using = concat!(
        "import { a, b, z } from './mod';\n",
        "export function multiUsing() { using a = getA(), b = getB(); return [a, b]; }\n",
        "export async function awaitUsing() { await using a = getA(), b = getB(); return [a, b]; }\n",
        "export function forUsing() { for (using z = require('./sub'); z; ) { z.run(); } }\n",
        "export function destructUsing() { using { a } = require('./sub'); return a(); }\n",
    );
    assert!(!deps_of("t.ts", ts_using, Some("multiUsing")).contains("import:./mod."));
    assert!(!deps_of("t.ts", ts_using, Some("awaitUsing")).contains("import:./mod."));
    let fu = deps_of("t.ts", ts_using, Some("forUsing"));
    assert!(fu.contains("import:./sub"), "{fu}");
    assert!(fu.contains("call:./sub.run"), "{fu}");
    assert!(!fu.contains("import:./mod.z"), "{fu}");
    let du = deps_of("t.ts", ts_using, Some("destructUsing"));
    assert!(du.contains("import:./sub.a"), "{du}");
    assert!(du.contains("call:./sub.a"), "{du}");
    assert!(!du.lines().any(|l| l == "import:./sub"), "{du}");
    assert!(!du.contains("import:./mod.a"), "{du}");

    // Pass 37 #20: forward param default shadowing, local enum/type/interface + enum_body, and TS type-binding owners
    let ts_scopes = concat!(
        "import { helper, Mode, A, Alias, Iface, T, K, R, Foo } from './mod';\n",
        "export function f1(a = () => helper(), helper = () => 1) { return a(); }\n",
        "export function build() {\n",
        "    enum Mode { A = 1, B = A }\n",
        "    type Alias = number;\n",
        "    interface Iface { x: number }\n",
        "    const v: Alias = 1;\n",
        "    const w: Iface = { x: v };\n",
        "    return Mode.B + w.x;\n",
        "}\n",
        "export declare function fsig<T>(x: T): T;\n",
        "export interface I {\n",
        "    m<T>(x: T): T;\n",
        "    <T>(x: T): T;\n",
        "    new <T>(x: T): T;\n",
        "    [K: string]: number;\n",
        "}\n",
        "export type FnT = <T>(x: T) => T;\n",
        "export type CtorT = new <T>(x: T) => T;\n",
        "export type Mapped = { [K in string]: K };\n",
        "export type Unwrap<X> = X extends Promise<infer R> ? R : never;\n",
        "export type NamedTuple = [Foo: number];\n",
    );
    for sel in [
        "f1",
        "build",
        "fsig",
        "I",
        "FnT",
        "CtorT",
        "Mapped",
        "Unwrap",
        "NamedTuple",
    ] {
        let deps = deps_of("t.ts", ts_scopes, Some(sel));
        assert!(
            !deps.contains("import:./mod."),
            "{sel} falsely retained ./mod import: {deps:?}"
        );
    }
}

#[test]
fn ts_enum_implicit_member_uses_enum_body_scope_and_nested_conditional_infer_isolated() {
    // Arrange & Act & Assert (Pass 38 #6): implicit enum member `C` inherits `A + 1` in `enum_body` scope
    let enum_src = concat!(
        "import { A } from './mod';\n",
        "export enum E {\n",
        "    A = 1,\n",
        "    B = A + 1,\n",
        "    C,\n",
        "}\n",
    );
    assert_eq!(deps_of("t.ts", enum_src, Some("E.B")), "");
    assert_eq!(deps_of("t.ts", enum_src, Some("E.C")), "");

    // Pass 38 #10: nested `conditional_type`'s `infer A` must NOT leak into outer conditional consequence
    let cond_src = concat!(
        "import { A } from './mod';\n",
        "export type T<X, Y> = X extends (Y extends infer A ? A : never) ? A : never;\n",
    );
    assert_eq!(deps_of("t.ts", cond_src, Some("T")), "import:./mod.A");
}

#[test]
fn ts_root_type_and_value_namespaces_stay_separated() {
    // Arrange & Act & Assert (#17)
    // Repro 1: `import type` + `import { type X }` coexist with local `const` of same name
    let s1 = concat!(
        "import type { Config } from './cfg';\n",
        "import type DefaultT from './def';\n",
        "import type * as NsT from './ns';\n",
        "import { valueFn, type InlineT } from './mix';\n",
        "const Config = { port: 80 };\n",
        "const DefaultT = 1;\n",
        "const NsT = 2;\n",
        "const InlineT = 3;\n",
        "export function useTypeAndVal(c: Config, d: DefaultT, n: NsT.Item, i: InlineT) {\n",
        "    return Config.port + DefaultT + NsT + InlineT + valueFn();\n",
        "}\n",
    );
    let d1 = deps_of("t.ts", s1, Some("useTypeAndVal"));
    assert!(d1.contains("import:./cfg.Config"), "{d1}");
    assert!(d1.contains("import:./def.default"), "{d1}");
    assert!(d1.contains("import:./ns"), "{d1}");
    assert!(d1.contains("import:./mix.InlineT"), "{d1}");
    assert!(d1.contains("import:./mix.valueFn"), "{d1}");
    assert!(d1.contains("call:./mix.valueFn"), "{d1}");
    assert!(!d1.contains("call:./cfg"), "{d1}");

    // Repro 2: value call does not resolve `import type` even without local fn
    let s2 = concat!(
        "import type { doWork } from './worker';\n",
        "export function callWithTypeImport() { return doWork(); }\n",
        "export function useTypeOnly(x: doWork) { return x; }\n",
    );
    assert_eq!(
        deps_of("t.ts", s2, Some("callWithTypeImport")),
        "call:doWork"
    );
    assert_eq!(
        deps_of("t.ts", s2, Some("useTypeOnly")),
        "import:./worker.doWork"
    );

    // Repro 3: root `type RuntimeVal` / `interface` shadows value import in type positions only
    let s3 = concat!(
        "import { RuntimeVal, IfaceVal } from './rt';\n",
        "type RuntimeVal = string;\n",
        "interface IfaceVal { id: number }\n",
        "export function useShadowedTypes(x: RuntimeVal, y: IfaceVal) { return RuntimeVal(y); }\n",
        "export type TypeOnlyShadow = RuntimeVal | IfaceVal;\n",
    );
    let d3 = deps_of("t.ts", s3, Some("useShadowedTypes"));
    assert!(d3.contains("call:./rt.RuntimeVal"), "{d3}");
    assert!(d3.contains("import:./rt.RuntimeVal"), "{d3}");
    assert!(!d3.contains("IfaceVal"), "{d3}");
    assert_eq!(deps_of("t.ts", s3, Some("TypeOnlyShadow")), "");

    // Repro 4: `import type { require }` does not shadow runtime CJS `require(...)`
    let s4 = concat!(
        "import type { require } from './req_type';\n",
        "const m = require('./real_mod');\n",
        "export function useMod(r: require) { return m.go(r); }\n",
    );
    let d4 = deps_of("t.ts", s4, Some("useMod"));
    assert_eq!(
        d4,
        "call:./real_mod.go\nimport:./real_mod\nimport:./req_type.require"
    );
    let f4 = deps_of("t.ts", s4, None);
    assert!(f4.contains("import:./real_mod"), "{f4}");
}

#[test]
fn js_var_require_overwrites_hoisted_function_declaration() {
    // Arrange (#41.1)
    let src = concat!(
        "export function varFnHoist() {\n",
        "    var h = require('./other');\n",
        "    function h() { return 1; }\n",
        "    return h();\n",
        "}\n",
    );

    // Act & Assert
    assert_eq!(
        deps_of("t.js", src, Some("varFnHoist")),
        "call:./other\ncall:require\nimport:./other"
    );
}

#[test]
fn ts_large_enum_uses_cached_members_near_linearly() {
    use std::fmt::Write as _;
    use std::time::Instant;

    // Arrange (#20): 3,000 enum members on a single ParsedSource
    let mut src = String::from("import { M0 } from './mod';\nexport enum BigEnum {\n    M0 = 1,\n");
    for i in 1..3_000usize {
        writeln!(src, "    M{i} = M0 + {i},").unwrap();
    }
    src.push_str("}\n");
    let tree = parse_source(crate::extractors::LanguageId::TypeScript, &src).unwrap();
    let parsed = ParsedSource::new(crate::extractors::LanguageId::TypeScript, src, tree);

    // Act
    let start = Instant::now();
    for i in 0..3_000usize {
        let sel = format!("BigEnum.M{i}");
        let got = extract_from_tree_cached(&parsed, Some(&sel), SliceKind::Deps, &sel).unwrap();
        assert_eq!(got.canonical, "", "member {sel} leaked external M0 import");
    }
    let elapsed = start.elapsed();

    // Assert
    assert!(
        elapsed.as_secs_f64() < 5.0,
        "3000 TS enum members took too long: {elapsed:?}"
    );
}

#[test]
fn ts_import_type_in_typeof_type_query_resolves_unless_shadowed_by_runtime_value() {
    // Arrange (#13)
    let src = concat!(
        "import type { Foo } from './types';\n",
        "import type * as NS from './ns';\n",
        "import type { LocalConst, ParamVal, DeclVal, ExportedVal } from './shadowed';\n",
        "import { RuntimeVal } from './runtime';\n",
        "const LocalConst = 1;\n",
        "declare const DeclVal: { a: number };\n",
        "export const ExportedVal = 2;\n",
        "export type T1 = typeof Foo;\n",
        "export type T2 = typeof NS.Member;\n",
        "export type T3 = typeof RuntimeVal;\n",
        "export type T4 = typeof LocalConst;\n",
        "export type T5 = typeof DeclVal;\n",
        "export type T6 = typeof ExportedVal;\n",
        "export function fnShadow(ParamVal: number): typeof ParamVal { return ParamVal; }\n",
        "export function fnUnshadowed(): typeof Foo { return {} as any; }\n",
    );

    // Act & Assert
    assert_eq!(deps_of("t.ts", src, Some("T1")), "import:./types.Foo");
    assert_eq!(deps_of("t.ts", src, Some("T2")), "import:./ns");
    assert_eq!(
        deps_of("t.ts", src, Some("T3")),
        "import:./runtime.RuntimeVal"
    );
    assert_eq!(deps_of("t.ts", src, Some("T4")), "");
    assert_eq!(deps_of("t.ts", src, Some("T5")), "");
    assert_eq!(deps_of("t.ts", src, Some("T6")), "");
    assert_eq!(deps_of("t.ts", src, Some("fnShadow")), "");
    assert_eq!(
        deps_of("t.ts", src, Some("fnUnshadowed")),
        "import:./types.Foo"
    );
}

#[test]
fn test_local_scopes_js_pass42_import_alias_dotted_ns_block_fn_and_decoded_imports() {
    // #13 & #37: import_alias and dotted namespaces shadow both value/type imports and `require`.
    let shadow_src = r#"
import type { Foo, Bar, NS } from './types';
namespace Inner { export const A = 1; export const B = 2; }
import Foo = Inner.A;
export import Bar = Inner.B;
namespace NS.Sub {}
export function useAlias(): [typeof Foo, Bar, typeof NS] {
    return null as unknown as [typeof Foo, Bar, typeof NS];
}
export function checkReq() {
    import("./\u{6d}od");
    return require("./other");
}
"#;
    assert_eq!(deps_of("s.ts", shadow_src, Some("useAlias")), "");
    // #38: dynamic import string literal decoded cleanly.
    assert_eq!(
        deps_of("s.ts", shadow_src, Some("checkReq")),
        "call:require\nimport:./mod\nimport:./other"
    );

    // #13 + #37: import_alias / dotted namespace shadowing `require` suppresses `import:./other`.
    let req_alias_src =
        "import require = NS.Req;\nexport function f() { return require('./other'); }\n";
    assert_eq!(deps_of("ra.ts", req_alias_src, Some("f")), "call:require");
    let req_ns_src =
        "namespace require.sub {}\nexport function f() { return require('./other'); }\n";
    assert_eq!(deps_of("rn.ts", req_ns_src, Some("f")), "call:require");

    // #40: block-scoped function Foo does NOT shadow root `import type { Foo }` in `typeof Foo`.
    let block_fn_src = r"
import type { Foo } from './types';
if (cond) {
    function Foo() {}
}
export function topFn() {
    return 1;
}
export type TBlock = typeof Foo;
export function fnUnshadowed() {
    return null as unknown as typeof Foo;
}
";
    assert_eq!(
        deps_of("b.ts", block_fn_src, Some("TBlock")),
        "import:./types.Foo"
    );
    assert_eq!(
        deps_of("b.ts", block_fn_src, Some("fnUnshadowed")),
        "import:./types.Foo"
    );

    // #38: ES2022 `export { "" as empty } from "./m";` emits file-level dep.
    let empty_reexport = "export { \"\" as empty } from \"./m\";\n";
    assert_eq!(deps_of("e.js", empty_reexport, None), "import:./m");
}

#[test]
fn test_js_ts_pass45_type_params_cached_budgeted_and_1500x1500_linear() {
    use std::fmt::Write as _;
    use std::time::{Duration, Instant};

    use crate::extractors::languages::{LanguageId, collect_js_type_param_names};

    // Correctness check: class type param shadows import type { T0 }, while Outer still emits
    let small = concat!(
        "import type { T0, Outer } from './types';\n",
        "class C<T0> {\n",
        "    m(a: T0, b: Outer) {}\n",
        "}\n",
    );
    assert_eq!(deps_of("a.ts", small, Some("C.m")), "import:./types.Outer");

    // Perf regression (#6): 1,500 type params x 1,500 methods queried on C & members
    let mut big = String::with_capacity(64 * 1024);
    big.push_str("import type { T0, Outer } from './types';\nclass C<");
    for i in 0..1_500usize {
        if i > 0 {
            big.push(',');
        }
        write!(big, "T{i}").unwrap();
    }
    big.push_str("> {\n");
    for i in 0..1_500usize {
        writeln!(big, "    m{i}(a: T{i}, b: Outer) {{}}").unwrap();
    }
    big.push_str("}\n");

    let start = Instant::now();
    let tree = parse_source(LanguageId::TypeScript, &big).unwrap();
    let parsed = ParsedSource::new(LanguageId::TypeScript, big, tree);

    let c_deps = extract_from_tree_cached(&parsed, Some("C"), SliceKind::Deps, "big.ts#C").unwrap();
    assert_eq!(c_deps.canonical, "import:./types.Outer");

    for i in 0..1_500usize {
        let sel = format!("C.m{i}");
        let got = extract_from_tree_cached(&parsed, Some(&sel), SliceKind::Deps, &sel).unwrap();
        assert_eq!(got.canonical, "import:./types.Outer");
    }
    let elapsed = start.elapsed();

    assert!(
        elapsed < Duration::from_secs(8),
        "1,500 type params x 1,500 members took {elapsed:?}"
    );
    assert_eq!(
        collect_js_type_param_names(
            parsed.root_node().named_child(1).unwrap(),
            parsed.source_bytes()
        )
        .unwrap()
        .len(),
        1_500
    );
}

#[test]
fn test_js_ts_pass45_type_params_cache_hit_and_budget_charging() {
    use std::fmt::Write as _;
    use std::sync::Arc;

    use crate::extractors::languages::{LanguageId, collect_js_type_param_names};
    use crate::extractors::treesitter::ExtractionBudget;
    use crate::extractors::treesitter::local_scopes_js::build_js_enclosing_scopes;

    let mut src = String::from("import type { T0 } from './types';\nclass C<");
    for i in 0..1_500usize {
        if i > 0 {
            src.push(',');
        }
        write!(src, "T{i}").unwrap();
    }
    src.push_str("> {\n    m0(a: T0) {}\n}\n");

    let tree = parse_source(LanguageId::TypeScript, &src).unwrap();
    let parsed = ParsedSource::new(LanguageId::TypeScript, src, tree);
    let class_node = parsed.root_node().named_child(1).unwrap();
    let class_body = class_node.child_by_field_name("body").unwrap();
    let mut m_cur = class_body.walk();
    let first_method = class_body
        .named_children(&mut m_cur)
        .find(|n| n.kind() == "method_definition")
        .unwrap();

    let mut calls = 0usize;
    let first_tp = parsed
        .get_or_insert_js_type_params(class_node.id(), || {
            calls += 1;
            collect_js_type_param_names(class_node, parsed.source_bytes())
        })
        .unwrap();
    let second_tp = parsed
        .get_or_insert_js_type_params(class_node.id(), || {
            calls += 1;
            None
        })
        .unwrap();
    assert_eq!(calls, 1, "js_type_params must cache per owner node id");
    assert!(Arc::ptr_eq(&first_tp, &second_tp));

    let mut small_budget = ExtractionBudget::with_limits(500, usize::MAX);
    assert!(
        build_js_enclosing_scopes(&parsed, first_method, "C.m0", &mut small_budget).is_err(),
        "1,500 type params must fail closed when budget is exceeded"
    );

    let mut generous_budget = ExtractionBudget::with_limits(10_000, usize::MAX);
    let frames =
        build_js_enclosing_scopes(&parsed, first_method, "C.m0", &mut generous_budget).unwrap();
    assert!(generous_budget.visits() >= 1_500);
    assert!(frames.iter().any(|f| f.is_type_shadowed("T1499")));
}

#[test]
fn test_js_ts_pass45_subscript_require_dynamic_import_and_computed_cjs_deps() {
    let src = concat!(
        "const run = require('./mod')['run'];\n",
        "const stop = require('./mod')[`stop`];\n",
        "const { ['exec']: execFn, [`halt`]: haltFn } = require('./cjs.cjs');\n",
        "async function use() {\n",
        "    const { ['a']: aFn } = await import('./esm.mjs');\n",
        "    const b = (await import('./esm2.mjs'))['b'];\n",
        "    const dyn1 = require('./dynmod')[dynKey];\n",
        "    const dyn2 = (await import('./dynesm'))[dynKey];\n",
        "    return [run(), stop(), execFn(), haltFn(), aFn(), b(), dyn1, dyn2];\n",
        "}\n",
    );
    assert_eq!(
        deps_of("u.ts", src, Some("use")),
        concat!(
            "call:./cjs.cjs.exec\n",
            "call:./cjs.cjs.halt\n",
            "call:./esm.mjs.a\n",
            "call:./esm2.mjs.b\n",
            "call:./mod.run\n",
            "call:./mod.stop\n",
            "call:require\n",
            "import:./cjs.cjs.exec\n",
            "import:./cjs.cjs.halt\n",
            "import:./dynesm\n",
            "import:./dynmod\n",
            "import:./esm.mjs.a\n",
            "import:./esm2.mjs.b\n",
            "import:./mod.run\n",
            "import:./mod.stop",
        )
    );
}

#[test]
fn test_js_ts_pass45_type_only_export_default_resolves_type_ns_not_value_ns() {
    let src_outer_type_kw = concat!(
        "import type { Foo } from './types';\n",
        "const Foo = 1;\n",
        "export type { Foo as default };\n",
    );
    assert_eq!(
        deps_of("a.ts", src_outer_type_kw, Some("default")),
        "import:./types.Foo"
    );

    let src_inner_type_kw = concat!(
        "import type { Bar } from './types';\n",
        "const Bar = 1;\n",
        "export { type Bar as default };\n",
    );
    assert_eq!(
        deps_of("b.ts", src_inner_type_kw, Some("default")),
        "import:./types.Bar"
    );

    let src_shadowed_by_local_type = concat!(
        "import { Baz } from './val';\n",
        "type Baz = string;\n",
        "export type { Baz as default };\n",
    );
    assert_eq!(
        deps_of("c.ts", src_shadowed_by_local_type, Some("default")),
        ""
    );

    let src_shadowed_inner_kw = concat!(
        "import { Qux } from './val';\n",
        "type Qux = string;\n",
        "export { type Qux as default };\n",
    );
    assert_eq!(deps_of("d.ts", src_shadowed_inner_kw, Some("default")), "");
}

#[test]
fn test_js_ts_pass45_conditional_root_var_preserves_and_merges_require_bindings() {
    let mock_overwrite = concat!(
        "var svc = require('./svc.cjs');\n",
        "if (cond) { var svc = () => 'mock'; }\n",
        "export function useSvc() { return svc.run(); }\n",
    );
    assert_eq!(
        deps_of("a.js", mock_overwrite, Some("useSvc")),
        "call:./svc.cjs.run\nimport:./svc.cjs"
    );

    let multi_require = concat!(
        "var db = require('./db-a.cjs');\n",
        "if (cond) { var db = require('./db-b.cjs'); }\n",
        "export function query() { return db.find(); }\n",
        "export function shadowed(db) { return db.find(); }\n",
    );
    assert_eq!(
        deps_of("b.js", multi_require, Some("query")),
        "call:./db-a.cjs.find\ncall:./db-b.cjs.find\nimport:./db-a.cjs\nimport:./db-b.cjs"
    );
    assert_eq!(
        deps_of("b.js", multi_require, Some("shadowed")),
        "call:*.find"
    );

    let destructured_multi = concat!(
        "var { find } = require('./db-a.cjs');\n",
        "if (cond) { var { find } = require('./db-b.cjs'); }\n",
        "export function runFind() { return find(); }\n",
    );
    assert_eq!(
        deps_of("c.js", destructured_multi, Some("runFind")),
        "call:./db-a.cjs.find\ncall:./db-b.cjs.find\nimport:./db-a.cjs.find\nimport:./db-b.cjs.find"
    );

    // Changing either branch module path invalidates `#query` deps evidence.
    let multi_edited_b = multi_require.replace("./db-b.cjs", "./db-c.cjs");
    assert_ne!(
        deps_of("b.js", multi_require, Some("query")),
        deps_of("b.js", &multi_edited_b, Some("query"))
    );
}

#[test]
fn test_js_ts_pass45_param_decorators_evaluated_in_outer_scope() {
    let src = concat!(
        "import { p, dec, req } from './mod';\n",
        "export class C {\n",
        "    m(@dec(p, req) p: any, @dec(require('./opt-req')) require?: any) {\n",
        "        return p + require('./body-fake');\n",
        "    }\n",
        "}\n",
    );
    let out = deps_of("p.ts", src, Some("C.m"));
    assert!(out.contains("call:./mod.dec"), "{out}");
    assert!(out.contains("import:./mod.p"), "{out}");
    assert!(out.contains("import:./mod.req"), "{out}");
    assert!(out.contains("import:./opt-req"), "{out}");
    assert!(!out.contains("body-fake"), "{out}");
}

#[test]
fn test_js_ts_pass45_shadowed_builtin_receiver_and_fn_not_dropped_as_noise() {
    let src = concat!(
        "const Math = { min: () => 42 };\n",
        "const parseInt = () => 1;\n",
        "export function f() { return Math.min(1, 2) + parseInt('1'); }\n",
        "export function h() { return Object.keys({}); }\n",
    );
    assert_eq!(deps_of("b.ts", src, Some("f")), "call:*.min\ncall:parseInt");
    assert_eq!(deps_of("b.ts", src, Some("h")), "");

    let type_only_shadow = concat!(
        "import type { Math } from './t';\n",
        "export function g() { return Math.min(1, 2); }\n",
    );
    assert_eq!(deps_of("c.ts", type_only_shadow, Some("g")), "");
}

#[test]
fn test_js_ts_pass45_ts_namespace_module_is_function_like_var_scope() {
    let src = concat!(
        "import { ext } from './mod';\n",
        "namespace A {\n",
        "    var require = () => ({});\n",
        "    var ext = 1;\n",
        "    var scoped = globalThing;\n",
        "    require('./fake-a');\n",
        "    ext();\n",
        "}\n",
        "module B {\n",
        "    if (cond) { var require = () => ({}); }\n",
        "    require('./fake-b');\n",
        "}\n",
        "namespace C {\n",
        "    var innerOnly = require('./ns-real');\n",
        "    innerOnly.run();\n",
        "}\n",
        "export function useReal() { return [require('./real'), ext(), innerOnly.run()]; }\n",
    );
    let whole = deps_of("ns.ts", src, None);
    assert!(whole.contains("import:./mod"), "{whole}");
    assert!(whole.contains("import:./real"), "{whole}");
    assert!(whole.contains("import:./ns-real"), "{whole}");
    assert!(!whole.contains("fake-a"), "{whole}");
    assert!(!whole.contains("fake-b"), "{whole}");

    // Namespace `var ext` and `var innerOnly` must NOT shadow or leak to top-level `useReal`.
    assert_eq!(
        deps_of("ns.ts", src, Some("useReal")),
        "call:*.run\ncall:./mod.ext\ncall:require\nimport:./mod.ext\nimport:./real"
    );
}

#[test]
fn test_js_ts_pass45_empty_string_es2022_import_name_has_no_trailing_dot() {
    let src = concat!(
        "import { \"\" as empty } from \"./m.mjs\";\n",
        "import type { \"\" as EmptyT } from \"./t.mjs\";\n",
        "export function f(x: EmptyT) { return empty(x); }\n",
    );
    assert_eq!(
        deps_of("empty.ts", src, Some("f")),
        "call:./m.mjs\nimport:./m.mjs\nimport:./t.mjs"
    );
    assert_eq!(
        deps_of("empty.ts", src, None),
        "import:./m.mjs\nimport:./t.mjs"
    );
}

#[test]
fn test_js_ts_pass46_fn_conditional_var_preserves_targets_and_respects_lexical_shadowing() {
    let src = concat!(
        "import { ext } from './outer';\n",
        "function f1(cond) {\n",
        "    var db = require('./db-a');\n",
        "    if (cond) { var db = () => 'mock'; }\n",
        "    return db.run();\n",
        "}\n",
        "function f2(cond) {\n",
        "    var db = require('./db-a');\n",
        "    if (cond) { var db = require('./db-b'); }\n",
        "    return db.run();\n",
        "}\n",
        "function fShadow(cond) {\n",
        "    var db = require('./db-a');\n",
        "    if (cond) { var db = require('./db-b'); }\n",
        "    {\n",
        "        let db = { run: () => 1 };\n",
        "        return db.run();\n",
        "    }\n",
        "}\n",
        "function fOuterShadow(cond) {\n",
        "    if (cond) { var ext = () => 'local'; }\n",
        "    return ext.run();\n",
        "}\n",
        "function fDestr(cond) {\n",
        "    var { run } = require('./db-a');\n",
        "    if (cond) { var { run } = require('./db-b'); }\n",
        "    return run();\n",
        "}\n",
        "function fNestedArrow(cond) {\n",
        "    var db = require('./db-a');\n",
        "    if (cond) { var db = require('./db-b'); }\n",
        "    const inner = () => db.run();\n",
        "    return inner();\n",
        "}\n",
        "function fNestedShadow(cond) {\n",
        "    var db = require('./db-a');\n",
        "    if (cond) { var db = require('./db-b'); }\n",
        "    const inner = (db) => db.run();\n",
        "    return inner({ run: () => 1 });\n",
        "}\n",
    );

    assert_eq!(
        deps_of("fn_var.ts", src, Some("f1")),
        "call:./db-a.run\ncall:require\nimport:./db-a"
    );
    assert_eq!(
        deps_of("fn_var.ts", src, Some("f2")),
        "call:./db-a.run\ncall:./db-b.run\ncall:require\nimport:./db-a\nimport:./db-b"
    );
    assert_eq!(
        deps_of("fn_var.ts", src, Some("fShadow")),
        "call:*.run\ncall:require\nimport:./db-a\nimport:./db-b"
    );
    assert_eq!(
        deps_of("fn_var.ts", src, Some("fOuterShadow")),
        "call:*.run"
    );
    assert_eq!(
        deps_of("fn_var.ts", src, Some("fDestr")),
        "call:./db-a.run\ncall:./db-b.run\ncall:require\nimport:./db-a.run\nimport:./db-b.run"
    );
    assert_eq!(
        deps_of("fn_var.ts", src, Some("fNestedArrow")),
        "call:./db-a.run\ncall:./db-b.run\ncall:inner\ncall:require\nimport:./db-a\nimport:./db-b"
    );
    assert_eq!(
        deps_of("fn_var.ts", src, Some("fNestedShadow")),
        "call:*.run\ncall:inner\ncall:require\nimport:./db-a\nimport:./db-b"
    );
}

#[test]
fn test_js_ts_pass46_enclosing_ns_scope_preserves_js_multi() {
    use crate::extractors::languages::LanguageId;
    use crate::extractors::treesitter::ExtractionBudget;
    use crate::extractors::treesitter::local_scopes_js::build_js_enclosing_scopes;

    let ns_src = concat!(
        "namespace Ns {\n",
        "    var db = require('./db-a');\n",
        "    if (cond) { var db = require('./db-b'); }\n",
        "    function run() { return db.run(); }\n",
        "}\n",
    );
    let ns_tree = parse_source(LanguageId::TypeScript, ns_src).unwrap();
    let ns_parsed = ParsedSource::new(LanguageId::TypeScript, ns_src.to_owned(), ns_tree);
    let mut stack = vec![ns_parsed.root_node()];
    let mut call_node = None;
    while let Some(n) = stack.pop() {
        if n.kind() == "call_expression" {
            call_node = Some(n);
            break;
        }
        let mut cur = n.walk();
        stack.extend(n.children(&mut cur));
    }
    let mut budget = ExtractionBudget::with_limits(10_000, usize::MAX);
    let frames =
        build_js_enclosing_scopes(&ns_parsed, call_node.unwrap(), "Ns.run", &mut budget).unwrap();
    let lookup = ns_parsed.import_lookup().with_local_scopes(&frames);
    assert_eq!(
        lookup.js_multi_targets("db"),
        Some(["./db-a".to_owned(), "./db-b".to_owned()].as_slice())
    );
}

#[test]
fn test_js_ts_pass46_multi_import_repeated_calls_scale_linearly_root_and_fn() {
    use std::fmt::Write as _;
    use std::time::{Duration, Instant};

    use crate::extractors::languages::LanguageId;

    const M: usize = 2_000;
    const N: usize = 5_000;

    let mut root_src = String::with_capacity(M * 32 + N * 8);
    root_src.push_str("var x = require('m0');\n");
    for i in 1..M {
        writeln!(root_src, "if (c) {{ var x = require('m{i}'); }}").unwrap();
    }
    root_src.push_str("export function f() {\n");
    for _ in 0..N {
        root_src.push_str("    x();\n");
    }
    root_src.push_str("}\n");

    let mut fn_src = String::with_capacity(M * 32 + N * 10);
    fn_src.push_str("export function f(c) {\n    var x = require('m0');\n");
    for i in 1..M {
        writeln!(fn_src, "    if (c) {{ var x = require('m{i}'); }}").unwrap();
    }
    for _ in 0..N {
        fn_src.push_str("    x.run();\n");
    }
    fn_src.push_str("}\n");

    let max_elapsed = if cfg!(debug_assertions) {
        Duration::from_secs(8)
    } else {
        Duration::from_millis(100)
    };

    for (label, src, expected_call_prefix) in
        [("root", &root_src, "call:m"), ("fn", &fn_src, "call:m")]
    {
        let tree = parse_source(LanguageId::JavaScript, src).unwrap();
        let parsed = ParsedSource::new(LanguageId::JavaScript, src.clone(), tree);
        let start = Instant::now();
        let res = extract_from_tree_cached(&parsed, Some("f"), SliceKind::Deps, label).unwrap();
        let elapsed = start.elapsed();

        assert!(
            elapsed < max_elapsed,
            "{label} multi-import (M={M}, N={N}) took too long: {elapsed:?}"
        );
        let calls = res
            .canonical
            .lines()
            .filter(|l| l.starts_with(expected_call_prefix))
            .count();
        let imports = res
            .canonical
            .lines()
            .filter(|l| l.starts_with("import:m"))
            .count();
        assert_eq!(calls, M, "{label}: expected {M} call targets");
        assert_eq!(imports, M, "{label}: expected {M} import targets");
    }
}

#[test]
fn test_js_ts_pass47_var_early_return_finally_with_and_for_in_of_deps() {
    // #11: early return + later `var x = ...` (require and non-require)
    let early_ret_req = concat!(
        "export function f(cond) {\n",
        "    if (cond) { var x = require('./m1'); return x.run(); }\n",
        "    var x = require('./m2');\n",
        "    return x.run();\n",
        "}\n",
    );
    assert_eq!(
        deps_of("e1.js", early_ret_req, Some("f")),
        "call:./m1.run\ncall:./m2.run\ncall:require\nimport:./m1\nimport:./m2"
    );

    let early_ret_other = concat!(
        "export function f(cond) {\n",
        "    if (cond) { var x = require('./m1'); return x.run(); }\n",
        "    var x = getOther();\n",
        "    return x.run();\n",
        "}\n",
    );
    assert_eq!(
        deps_of("e2.js", early_ret_other, Some("f")),
        "call:./m1.run\ncall:getOther\ncall:require\nimport:./m1"
    );

    // #11: try/finally must not drop try's require binding
    let try_finally = concat!(
        "export function f() {\n",
        "    try { var x = require('./m1'); return x.fromTry(); }\n",
        "    finally { var x = require('./m2'); }\n",
        "}\n",
    );
    let tf_deps = deps_of("tf.js", try_finally, Some("f"));
    assert!(tf_deps.contains("call:./m1.fromTry"), "{tf_deps}");
    assert!(tf_deps.contains("import:./m1"), "{tf_deps}");

    // #12: `with (obj)` body is conditional wrt outer `var x`
    let with_src = concat!(
        "export function f(obj) {\n",
        "    var x = require('./m1');\n",
        "    with (obj) { var x = require('./m2'); }\n",
        "    return x.run();\n",
        "}\n",
    );
    assert_eq!(
        deps_of("w.js", with_src, Some("f")),
        "call:./m1.run\ncall:./m2.run\ncall:require\nimport:./m1\nimport:./m2"
    );

    // #25: function-level and root-level `for (var x of/in ...)` retain prior `require('./m1')`
    let fn_for_of = concat!(
        "export function f(items) {\n",
        "    var x = require('./m1');\n",
        "    for (var x of items) { return x.inLoop(); }\n",
        "    return x.after();\n",
        "}\n",
    );
    assert_eq!(
        deps_of("fo.js", fn_for_of, Some("f")),
        "call:./m1.after\ncall:./m1.inLoop\ncall:require\nimport:./m1"
    );

    for root_loop in ["for (var x of []) {}", "for (var x in {}) {}"] {
        let root_src = format!(
            "var x = require('./m1');\n{root_loop}\nexport function f() {{ return x.after(); }}\n"
        );
        assert_eq!(
            deps_of("rl.js", &root_src, Some("f")),
            "call:./m1.after\nimport:./m1",
            "failed for {root_loop}"
        );
    }
}

#[test]
fn test_js_ts_pass48_29_root_var_redecl_keeps_prior_require_and_import() {
    let root_var_cjs = concat!(
        "function run() { return dep.run(); }\n",
        "if (process.env.FAST) { var dep = require('./mod-a'); module.exports = run; return; }\n",
        "var dep = { run: () => 42 };\n",
    );
    let run_cjs = deps_of("p29_cjs.js", root_var_cjs, Some("run"));
    assert!(run_cjs.contains("import:./mod-a"), "{run_cjs}");
    assert!(run_cjs.contains("call:./mod-a.run"), "{run_cjs}");

    let root_var_esm = concat!(
        "async function run() { return dep.run(); }\n",
        "if (process.env.FAST) { var dep = await import('./mod-a'); return; }\n",
        "var dep = { run: () => 42 };\n",
    );
    let run_esm = deps_of("p29_esm.mjs", root_var_esm, Some("run"));
    assert!(run_esm.contains("import:./mod-a"), "{run_esm}");
    assert!(run_esm.contains("call:./mod-a.run"), "{run_esm}");

    let root_var_multi = concat!(
        "var dep = require('./mod-a');\n",
        "var dep = require('./mod-b');\n",
        "export function run() { return dep.run(); }\n",
    );
    assert_eq!(
        deps_of("p29_multi.js", root_var_multi, Some("run")),
        "call:./mod-a.run\ncall:./mod-b.run\nimport:./mod-a\nimport:./mod-b"
    );

    let root_var_builtin = concat!(
        "var Math = { min: () => 999 };\n",
        "export function f() { return Math.min(1, 2); }\n",
    );
    assert_eq!(
        deps_of("p29_builtin.js", root_var_builtin, Some("f")),
        "call:*.min"
    );
}

#[test]
fn test_js_ts_pass48_30_catch_var_resolves_without_leaking_outer() {
    let catch_pos = concat!(
        "\"use strict\";\n",
        "function f() { try { throw new Error(\"boom\"); } catch (e) { var e = require('./secret'); return e.map(); } }\n",
        "async function g() { try { throw 1; } catch (e) { var e = await import('./dyn-secret'); return e.map(); } }\n",
        "function h(c) { try { throw 1; } catch (e) { if (c) { var e = require('./a'); } var e = require('./b'); const cl = () => e.map(); return cl(); } }\n",
    );
    let catch_f = deps_of("p30.js", catch_pos, Some("f"));
    assert!(catch_f.contains("call:./secret.map"), "{catch_f}");
    assert!(catch_f.contains("import:./secret"), "{catch_f}");
    let catch_g = deps_of("p30.js", catch_pos, Some("g"));
    assert!(catch_g.contains("call:./dyn-secret.map"), "{catch_g}");
    assert!(catch_g.contains("import:./dyn-secret"), "{catch_g}");
    let catch_h = deps_of("p30.js", catch_pos, Some("h"));
    assert!(catch_h.contains("call:./a.map"), "{catch_h}");
    assert!(catch_h.contains("call:./b.map"), "{catch_h}");
}

#[test]
fn test_js_ts_pass48_30_catch_var_negative_controls() {
    let catch_neg = concat!(
        "function noInner() { var e = require('./outer'); try { throw 1; } catch (e) { return e.customOp(); } }\n",
        "function bothInnerAndOuter() { var e = require('./outer'); try { throw 1; } catch (e) { var e = require('./secret'); return e.map(); } }\n",
        "function nestedCatch() { try { throw 1; } catch (e) { try { throw 2; } catch (e) { var e = require('./inner'); } return e.customOp(); } }\n",
        "function letInsideCatch() { try { throw 1; } catch (e) { var e = require('./secret'); { let e = { customOp: () => 1 }; return e.customOp(); } } }\n",
    );
    let no_inner = deps_of("p30_neg.js", catch_neg, Some("noInner"));
    assert!(!no_inner.contains("./outer."), "{no_inner}");
    assert!(no_inner.contains("call:*.customOp"), "{no_inner}");
    let both = deps_of("p30_neg.js", catch_neg, Some("bothInnerAndOuter"));
    assert!(both.contains("call:./secret.map"), "{both}");
    assert!(!both.contains("./outer."), "{both}");
    let nested = deps_of("p30_neg.js", catch_neg, Some("nestedCatch"));
    assert!(!nested.contains("./inner."), "{nested}");
    assert!(nested.contains("call:*.customOp"), "{nested}");
    let let_inner = deps_of("p30_neg.js", catch_neg, Some("letInsideCatch"));
    assert!(!let_inner.contains("./secret."), "{let_inner}");
    assert!(let_inner.contains("call:*.customOp"), "{let_inner}");
}

#[test]
fn test_js_ts_pass48_31_32_33_class_dec_for_var_and_ambient_module() {
    let class_dec_src = concat!(
        "function make() {\n",
        "    const dec = (x: any) => (c: any) => c;\n",
        "    return @dec(require('./real-dec')) class require extends require('./fake-ext') {\n",
        "        m() { return require('./fake-body'); }\n",
        "    };\n",
        "}\n",
    );
    assert_eq!(
        deps_of("p31.ts", class_dec_src, Some("make")),
        "call:dec\ncall:require\nimport:./real-dec"
    );
    assert_eq!(deps_of("p31.ts", class_dec_src, None), "import:./real-dec");

    let for_var_of_src = concat!(
        "const custom = { min: () => 999 };\n",
        "if (true) { for (var Math of [custom]) {} }\n",
        "export function f() { return Math.min(1, 2); }\n",
    );
    assert_eq!(deps_of("p32a.js", for_var_of_src, Some("f")), "call:*.min");

    let for_var_in_typeof = concat!(
        "import type { X } from './t';\n",
        "if (true) { for (var X in { a: 1 }) {} }\n",
        "export type T = typeof X;\n",
    );
    assert_eq!(deps_of("p32b.ts", for_var_in_typeof, Some("T")), "");

    let for_let_neg = concat!(
        "const custom = { min: () => 999 };\n",
        "if (true) { for (let Math of [custom]) {} }\n",
        "export function f() { return Math.min(1, 2); }\n",
    );
    assert_eq!(deps_of("p32c.js", for_let_neg, Some("f")), "");

    let ambient_dts = concat!(
        "declare module 'express' {\n",
        "    import { User } from './user';\n",
        "    import req = require('./req');\n",
        "    export interface Request { user?: User; extra?: import('./dyn').Extra; }\n",
        "}\n",
        "declare module 'pkg' {\n",
        "    export { Foo } from './foo';\n",
        "    export * from './bar';\n",
        "    var Math: any;\n",
        "}\n",
        "export function outer(u: User) { return [User(), Math.min(1, 2)]; }\n",
    );
    assert_eq!(
        deps_of("j6.d.ts", ambient_dts, None),
        concat!(
            "import:./bar.*\n",
            "import:./dyn.Extra\n",
            "import:./foo.Foo\n",
            "import:./req\n",
            "import:./user.User"
        )
    );
    assert_eq!(deps_of("j6.d.ts", ambient_dts, Some("outer")), "call:User");
}
