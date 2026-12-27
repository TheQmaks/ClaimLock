use crate::extractors::languages::{LanguageId, parse_source};
use crate::extractors::treesitter::{ParsedSource, extract_from_tree_cached};
use crate::models::SliceKind;

fn extract_deps(lang: LanguageId, src: &str, sel: Option<&str>, label: &str) -> String {
    let parsed = ParsedSource::new(lang, src.to_owned(), parse_source(lang, src).unwrap());
    extract_from_tree_cached(&parsed, sel, SliceKind::Deps, label)
        .unwrap()
        .canonical
}

#[test]
fn test_python_class_imports_isolate_methods_and_bind_class_body_decorators_and_defaults() {
    // Arrange (T1a + T1b)
    let render_method_isolation = |root_pkg: &str| {
        format!(
            concat!(
                "import {root_pkg} as json\n",
                "class C:\n",
                "    import simplejson as json\n",
                "    X = json.dumps(1)\n",
                "    F = lambda v=json.dumps(0): json.loads(v)\n",
                "    def m(self, x):\n",
                "        return json.dumps(x)\n",
                "def outer():\n",
                "    import orjson as json\n",
                "    class Inner:\n",
                "        import simplejson as json\n",
                "        def run(self, x):\n",
                "            return json.dumps(x)\n",
                "    return Inner\n",
            ),
            root_pkg = root_pkg,
        )
    };
    let s1 = render_method_isolation("json");
    let s2 = render_method_isolation("ujson");

    let render_deco = |pkg: &str| {
        format!(
            concat!(
                "class C:\n",
                "    from {pkg} import deco\n",
                "    @deco\n",
                "    def m(self, v=deco()):\n",
                "        return deco(v)\n",
                "    class Nested:\n",
                "        Y = deco()\n",
            ),
            pkg = pkg,
        )
    };
    let d1 = render_deco("pkg_a");
    let d2 = render_deco("pkg_b");

    // Act
    let cls1 = extract_deps(LanguageId::Python, &s1, Some("C"), "a.py#C");
    let cls2 = extract_deps(LanguageId::Python, &s2, Some("C"), "a.py#C");
    let attr_x = extract_deps(LanguageId::Python, &s1, Some("C.X"), "a.py#C.X");
    let lam_f = extract_deps(LanguageId::Python, &s1, Some("C.F"), "a.py#C.F");
    let outer = extract_deps(LanguageId::Python, &s1, Some("outer"), "a.py#outer");
    let cm1 = extract_deps(LanguageId::Python, &d1, Some("C.m"), "d.py#C.m");
    let cm2 = extract_deps(LanguageId::Python, &d2, Some("C.m"), "d.py#C.m");
    let nested_y = extract_deps(
        LanguageId::Python,
        &d1,
        Some("C.Nested.Y"),
        "d.py#C.Nested.Y",
    );

    // Assert: C.m resolves module-level `json` (changes to `ujson` in s2), NOT `simplejson`
    assert!(cls1.contains("call:json.dumps"), "got:\n{cls1}");
    assert!(cls2.contains("call:ujson.dumps"), "got:\n{cls2}");
    assert_ne!(cls1, cls2);
    // Class attribute X sees class-body import `simplejson`
    assert_eq!(attr_x, "call:simplejson.dumps\nimport:simplejson");
    // Lambda default sees class-body `simplejson`, while lambda body sees module-level `json`
    assert!(lam_f.contains("call:simplejson.dumps"), "got:\n{lam_f}");
    assert!(lam_f.contains("call:json.loads"), "got:\n{lam_f}");
    // Method inside class nested in `def outer` sees `outer`'s `orjson`, NOT `Inner`'s `simplejson`
    assert!(outer.contains("call:orjson.dumps"), "got:\n{outer}");
    assert!(!outer.contains("call:simplejson.dumps"), "got:\n{outer}");
    // Method decorator and default arg see class-body `from pkg_a import deco`, while body does not
    assert!(cm1.contains("call:pkg_a.deco"), "got:\n{cm1}");
    assert!(cm1.contains("import:pkg_a.deco"), "got:\n{cm1}");
    assert!(
        cm1.contains("call:deco"),
        "method body should not see class-scope deco:\n{cm1}"
    );
    assert_ne!(cm1, cm2);
    // Nested class body does not inherit outer class-body imports
    assert_eq!(nested_y, "call:deco");
}

#[test]
fn test_js_cjs_require_local_scopes_hoisted_var_and_nested_rest_destructuring() {
    // Arrange (T3)
    let make_src = |root_path: &str, local_path: &str, root_var: &str, deep_mod: &str| {
        format!(
            concat!(
                "const path = require('{root_path}');\n",
                "if (globalThis.flag) {{ var hoisted = require('{root_var}'); const blk = require('./block-only'); }}\n",
                "const {{ a: {{ b }}, c, ...rest }} = require('{deep_mod}');\n",
                "function shadowed(p) {{\n",
                "    const path = require('{local_path}');\n",
                "    return path.join(p);\n",
                "}}\n",
                "function usesRoot(p) {{\n",
                "    return path.join(p) + hoisted.run() + b() + rest.go() + blk.noop();\n",
                "}}\n",
                "function fnHoisted(flag) {{\n",
                "    if (flag) {{ var dyn = require('./fn-var'); }}\n",
                "    if (flag) {{ const scoped = require('./fn-block'); scoped.ping(); }}\n",
                "    return dyn.exec();\n",
                "}}\n",
            ),
            root_path = root_path,
            local_path = local_path,
            root_var = root_var,
            deep_mod = deep_mod,
        )
    };
    let s1 = make_src("path", "./mypath", "x", "deep_v1");
    let s2 = make_src("node:path", "./mypath", "x", "deep_v1");
    let s3 = make_src("path", "./otherpath", "y", "deep_v2");
    let js_deps =
        |src: &str, sel: Option<&str>| extract_deps(LanguageId::JavaScript, src, sel, "a.js");

    // Act
    let shad1 = js_deps(&s1, Some("shadowed"));
    let shad2 = js_deps(&s2, Some("shadowed"));
    let shad3 = js_deps(&s3, Some("shadowed"));
    let root1 = js_deps(&s1, Some("usesRoot"));
    let root3 = js_deps(&s3, Some("usesRoot"));
    let fn_h = js_deps(&s1, Some("fnHoisted"));
    let whole = js_deps(&s1, None);

    // Assert: fn-local require shadows root `path`; changing root does not drift `shadowed`
    assert!(shad1.contains("call:./mypath.join"), "got:\n{shad1}");
    assert!(shad1.contains("import:./mypath"), "got:\n{shad1}");
    assert!(!shad1.contains("import:path"), "got:\n{shad1}");
    assert_eq!(shad1, shad2);
    assert_ne!(shad1, shad3);

    // Assert: root hoisted `var`, nested `{a:{b}}`, and `...rest` bind cleanly while block `const` stays scoped
    assert!(root1.contains("call:x.run"), "got:\n{root1}");
    assert!(root1.contains("call:deep_v1.a.b"), "got:\n{root1}");
    assert!(root1.contains("call:deep_v1.go"), "got:\n{root1}");
    assert!(root1.contains("call:*.noop"), "got:\n{root1}");
    assert_ne!(root1, root3);

    // Assert: function-local hoisted `var`, nested block `const`, and whole-file deps resolve
    assert!(fn_h.contains("call:./fn-var.exec"), "got:\n{fn_h}");
    assert!(fn_h.contains("call:./fn-block.ping"), "got:\n{fn_h}");
    assert!(whole.contains("import:./mypath"), "got:\n{whole}");
    assert!(whole.contains("import:./block-only"), "got:\n{whole}");
    assert!(whole.contains("import:./fn-var"), "got:\n{whole}");
}

#[test]
fn test_python_pass35_comprehensions_global_class_order_del_shadows_lhs_and_decorated_params() {
    // Arrange (Pass 35 #10)
    let py_comp = concat!(
        "import ujson as json\n",
        "class C:\n",
        "    import simplejson as json\n",
        "    L = [json.dumps(x) for x in json.loads('[]') if json.ok(x)]\n",
        "    G = (json.dumps(x) for x in json.loads('[]'))\n",
    );
    let py_global = concat!(
        "import pkg_real as db\n",
        "def outer():\n",
        "    import pkg_outer as db\n",
        "    def inner():\n",
        "        global db\n",
        "        return db.query()\n",
        "    return inner\n",
    );
    let py_class_order = concat!(
        "import pkg_real as json\n",
        "class C:\n",
        "    X = json.dumps(1)\n",
        "    import simplejson as json\n",
        "    Y = json.dumps(2)\n",
        "    del json\n",
        "    W = json.dumps(3)\n",
    );
    let py_shadows = concat!(
        "import requests\n",
        "from wild import *\n",
        "def by_param(requests):\n",
        "    return requests.get()\n",
        "def by_local():\n",
        "    requests = 1\n",
        "    return requests.get()\n",
        "def by_comp(items):\n",
        "    return [requests.get() for requests in items]\n",
        "def lhs_only():\n",
        "    requests = 1\n",
        "    return 2\n",
        "def dec(f):\n",
        "    return f\n",
        "@dec\n",
        "def decorated(p):\n",
        "    return p\n",
    );

    // Act
    let comp_l = extract_deps(LanguageId::Python, py_comp, Some("C.L"), "a.py#C.L");
    let comp_g = extract_deps(LanguageId::Python, py_comp, Some("C.G"), "a.py#C.G");
    let glob_d = extract_deps(LanguageId::Python, py_global, Some("outer"), "a.py#outer");
    let ord_x = extract_deps(LanguageId::Python, py_class_order, Some("C.X"), "a.py#C.X");
    let ord_y = extract_deps(LanguageId::Python, py_class_order, Some("C.Y"), "a.py#C.Y");
    let ord_w = extract_deps(LanguageId::Python, py_class_order, Some("C.W"), "a.py#C.W");
    let ord_cls = extract_deps(LanguageId::Python, py_class_order, Some("C"), "a.py#C");
    let sh_param = extract_deps(LanguageId::Python, py_shadows, Some("by_param"), "s.py");
    let sh_local = extract_deps(LanguageId::Python, py_shadows, Some("by_local"), "s.py");
    let sh_comp = extract_deps(LanguageId::Python, py_shadows, Some("by_comp"), "s.py");
    let lhs_d = extract_deps(LanguageId::Python, py_shadows, Some("lhs_only"), "s.py");
    let dec_d = extract_deps(LanguageId::Python, py_shadows, Some("decorated"), "s.py");

    // Assert: PEP 227/709 comprehensions see class scope ONLY in first `for` iterable
    assert!(comp_l.contains("call:simplejson.loads"), "{comp_l}");
    assert!(comp_l.contains("call:ujson.dumps"), "{comp_l}");
    assert!(comp_l.contains("call:ujson.ok"), "{comp_l}");
    assert!(comp_g.contains("call:simplejson.loads"), "{comp_g}");
    assert!(comp_g.contains("call:ujson.dumps"), "{comp_g}");

    // Assert: `global db` resolves to module `pkg_real`, not `pkg_outer`
    assert!(glob_d.contains("call:pkg_real.query"), "{glob_d}");
    assert!(glob_d.contains("import:pkg_real"), "{glob_d}");

    // Assert: class body statement order & `del` honored for both member and whole-class slices
    assert_eq!(ord_x, "call:pkg_real.dumps\nimport:pkg_real");
    assert_eq!(ord_y, "call:simplejson.dumps\nimport:simplejson");
    assert_eq!(ord_w, "call:pkg_real.dumps\nimport:pkg_real");
    assert!(ord_cls.contains("call:pkg_real.dumps"), "{ord_cls}");
    assert!(ord_cls.contains("call:simplejson.dumps"), "{ord_cls}");

    // Assert: local shadows, assignment LHS, and decorated param do not leak outer/wildcard imports
    assert_eq!(sh_param, "call:*.get");
    assert_eq!(sh_local, "call:*.get");
    assert_eq!(sh_comp, "call:*.get");
    assert_eq!(lhs_d, "");
    assert!(!dec_d.contains("import:wild.*"), "{dec_d}");
}

const JS_PASS35_FIXTURE: &str = concat!(
    "import { first, k as rootK } from 'outer-esm';\n",
    "const db = require('./root');\n",
    "class C {\n",
    "    x = require('./field');\n",
    "    static {\n",
    "        var db = require('./static-real');\n",
    "        const c = require('./static-c');\n",
    "        db.query();\n",
    "        c.ping();\n",
    "    }\n",
    "}\n",
    "function loopAndSwitch(k, flag) {\n",
    "    for (const db = require('./for-real'); false;) { db.query(); }\n",
    "    switch (k) {\n",
    "        case 1: const db = require('./sw-real');\n",
    "        case 2: db.exec();\n",
    "    }\n",
    "    if (flag) require('./single-if');\n",
    "    const { a = require('./fallback') } = require('./main');\n",
    "    require('dotenv').config();\n",
    "    return require('./ret').run();\n",
    "}\n",
    "function varOrder(flag) {\n",
    "    if (flag) { var x = require('./first'); }\n",
    "    var x = require('./second');\n",
    "    return x.run();\n",
    "}\n",
    "function shadowReq(require) {\n",
    "    const fake = require('./fake');\n",
    "    return fake.go();\n",
    "}\n",
    "function shadowOther() {\n",
    "    const [first] = require('./pair');\n",
    "    const { 0: k } = require('./indexed');\n",
    "    return first() + k();\n",
    "}\n",
    "export default () => { const z = require('./exp-def'); return z(); };\n",
    "module.exports = require('./cjs-exp');\n",
);

#[test]
fn test_js_pass35_static_block_switch_for_inline_require_var_order_and_shadowing() {
    // Arrange (Pass 35 #9)
    let src = JS_PASS35_FIXTURE;

    // Act
    let cls_d = extract_deps(LanguageId::JavaScript, src, Some("C"), "a.js#C");
    let ls_d = extract_deps(LanguageId::JavaScript, src, Some("loopAndSwitch"), "a.js");
    let vo_d = extract_deps(LanguageId::JavaScript, src, Some("varOrder"), "a.js");
    let req_shadow_d = extract_deps(LanguageId::JavaScript, src, Some("shadowReq"), "a.js");
    let other_shadow_d = extract_deps(LanguageId::JavaScript, src, Some("shadowOther"), "a.js");
    let whole = extract_deps(LanguageId::JavaScript, src, None, "a.js");

    // Assert: class_static_block & class field
    assert!(cls_d.contains("call:./static-real.query"), "{cls_d}");
    assert!(cls_d.contains("import:./static-c"), "{cls_d}");
    assert!(cls_d.contains("import:./field"), "{cls_d}");
    assert!(!cls_d.contains("./root"), "{cls_d}");

    // Assert: for, switch cross-case, single-stmt if, default require, chained require
    assert!(ls_d.contains("call:./for-real.query"), "{ls_d}");
    assert!(ls_d.contains("call:./sw-real.exec"), "{ls_d}");
    assert!(ls_d.contains("import:./single-if"), "{ls_d}");
    assert!(ls_d.contains("import:./fallback"), "{ls_d}");
    assert!(ls_d.contains("import:dotenv"), "{ls_d}");
    assert!(ls_d.contains("import:./ret"), "{ls_d}");
    assert!(!ls_d.contains("./root"), "{ls_d}");

    // Assert: flow-insensitive hoisted `var` retains both branch and subsequent `require` targets
    assert!(vo_d.contains("call:./first.run"), "{vo_d}");
    assert!(vo_d.contains("call:./second.run"), "{vo_d}");

    // Assert: shadowed `require` does NOT emit fake CJS import; array/numeric destructure works
    assert!(!req_shadow_d.contains("./fake"), "{req_shadow_d}");
    assert!(
        other_shadow_d.contains("call:first") && !other_shadow_d.contains("outer-esm"),
        "{other_shadow_d}"
    );
    assert!(
        other_shadow_d.contains("call:./indexed.0"),
        "{other_shadow_d}"
    );
    for expected in [
        "import:./static-real",
        "import:./static-c",
        "import:./field",
        "import:./single-if",
        "import:./fallback",
        "import:dotenv",
        "import:./ret",
        "import:./exp-def",
        "import:./cjs-exp",
    ] {
        assert!(whole.contains(expected), "missing {expected} in:\n{whole}");
    }
    assert!(
        !whole.contains("./fake"),
        "leaked shadowed require:\n{whole}"
    );
}

#[test]
fn test_go_local_bindings_shadow_package_imports_across_params_vars_loops_and_switches() {
    // Arrange (Pass 36 #17a)
    let src = concat!(
        "package p\n",
        "import (\n",
        "    \"net/url\"\n",
        "    \"strings\"\n",
        ")\n",
        "type FakeURL struct{}\n",
        "func (FakeURL) String() string { return \"\" }\n",
        "func ParamShadows(url FakeURL) string { return url.String() }\n",
        "func (url FakeURL) RecvShadows() string { return url.String() }\n",
        "func NamedResult() (strings FakeURL) { return strings.String() }\n",
        "func VarShadows() string { strings := FakeURL{}; return strings.String() }\n",
        "func SelfInit() string { url := url.Values{}; return url.Encode() }\n",
        "func RangeShadows(xs []FakeURL) string { for _, url := range xs { return url.String() }; return \"\" }\n",
        "func TypeSwitchShadows(x any) string { switch url := x.(type) { case FakeURL: return url.String() }; return \"\" }\n",
        "func SelectShadows(ch chan FakeURL) string { select { case url := <-ch: return url.String() } }\n",
        "func LocalVarDecl() string { var strings FakeURL; return strings.String() }\n",
        "func RealImport() { _ = url.Values{} }\n",
    );

    // Act & Assert: shadowed locals emit `call:*.String` with zero package import leak
    for sel in [
        "ParamShadows",
        "FakeURL.RecvShadows",
        "NamedResult",
        "VarShadows",
        "RangeShadows",
        "TypeSwitchShadows",
        "SelectShadows",
        "LocalVarDecl",
    ] {
        let deps = extract_deps(LanguageId::Go, src, Some(sel), sel);
        assert_eq!(
            deps, "call:*.String",
            "{sel} leaked package import: {deps:?}"
        );
    }

    // Act & Assert: RHS of `url := url.Values{}` still resolves package `net/url`,
    // while subsequent `url.Encode()` resolves to shadowed local `*.Encode`
    let self_init = extract_deps(LanguageId::Go, src, Some("SelfInit"), "SelfInit");
    assert!(self_init.contains("import:net/url"), "{self_init}");
    assert!(self_init.contains("call:*.Encode"), "{self_init}");
    assert!(!self_init.contains("call:net/url.Encode"), "{self_init}");

    // Control: unshadowed package reference still emits `import:net/url`
    let real = extract_deps(LanguageId::Go, src, Some("RealImport"), "RealImport");
    assert_eq!(real, "import:net/url");
}

#[test]
fn test_go_labeled_stmt_type_switch_generic_receiver_and_dot_import_decl_lhs() {
    // Arrange (Pass 37 #8, #9, #25, #26)
    let src_scoped = concat!(
        "package p\n",
        "import \"fmt\"\n",
        "type fakeFmt struct{}\n",
        "func (fakeFmt) Println(...any) {}\n",
        "func Leak(x int) {\n",
        "    _ = x\n",
        "    { L: fmt := fakeFmt{}; fmt.Println(); if false { goto L } }\n",
        "    fmt.Println(\"real\")\n",
        "}\n",
        "func Miss() {\n",
        "    L: fmt := fakeFmt{}; fmt.Println(); if false { goto L }\n",
        "}\n",
        "func TypeSwitch(x any) {\n",
        "    switch fmt := x.(type) {\n",
        "    case fmt.Stringer:\n",
        "        _ = fmt.String()\n",
        "    }\n",
        "}\n",
    );
    let src_generic = concat!(
        "package p\n",
        "import T \"fmt\"\n",
        "type Holder[A T.Stringer] struct{}\n",
        "func (h Holder[T]) MethodExpr() any { return T.String }\n",
        "func (h *Holder[T]) PtrMethod() any { return T.String }\n",
    );
    let src_dot = concat!(
        "package p\n",
        "import . \"example.com/other\"\n",
        "func DotClean(a, b int) {\n",
        "    x := 1\n",
        "    var y = 2\n",
        "    const z = 3\n",
        "    _, _, _, _, _ = a, b, x, y, z\n",
        "}\n",
    );

    // Act & Assert (#8)
    let leak = extract_deps(LanguageId::Go, src_scoped, Some("Leak"), "Leak");
    assert!(leak.contains("import:fmt"), "{leak}");
    assert!(leak.contains("call:fmt.Println"), "{leak}");
    assert!(leak.contains("call:*.Println"), "{leak}");
    assert_eq!(
        extract_deps(LanguageId::Go, src_scoped, Some("Miss"), "Miss"),
        "call:*.Println"
    );

    // Act & Assert (#9)
    assert_eq!(
        extract_deps(LanguageId::Go, src_scoped, Some("TypeSwitch"), "TypeSwitch"),
        "call:*.String\nimport:fmt"
    );

    // Act & Assert (#25)
    for sel in ["Holder.MethodExpr", "Holder.PtrMethod"] {
        let deps = extract_deps(LanguageId::Go, src_generic, Some(sel), sel);
        assert!(
            !deps.contains("import:fmt"),
            "{sel} leaked import: {deps:?}"
        );
    }

    // Act & Assert (#26)
    assert_eq!(
        extract_deps(LanguageId::Go, src_dot, Some("DotClean"), "DotClean"),
        ""
    );
}

#[test]
fn test_go_predeclared_builtins_do_not_retain_dot_imports() {
    // Arrange (Pass 38 #16): Go predeclared builtins must NOT retain dot-imports
    let src_builtins = concat!(
        "package p\n",
        "import . \"example.com/app/other\"\n",
        "func UseBuiltins() int {\n",
        "    s := make([]int, 0, 4)\n",
        "    s = append(s, min(1, 2), max(3, 4))\n",
        "    p := new(int)\n",
        "    clear(s)\n",
        "    _ = p\n",
        "    return len(s) + cap(s)\n",
        "}\n",
    );
    assert_eq!(
        extract_deps(
            LanguageId::Go,
            src_builtins,
            Some("UseBuiltins"),
            "UseBuiltins"
        ),
        ""
    );
}

#[test]
fn test_go_dot_imports_ignore_unexported_idents_and_retain_range_select_assignments() {
    // Arrange (Pass 39 #15)
    let src = concat!(
        "package p\n",
        "import . \"example.com/dotpkg\"\n",
        "func UnexportedOnly(x localType) localType {\n",
        "    localHelper()\n",
        "    _ = pkgLocalVar\n",
        "    return x\n",
        "}\n",
        "func RangeAssign(xs []int) {\n",
        "    for Exported = range xs {}\n",
        "}\n",
        "func RangeDecl(xs []int) {\n",
        "    for Exported := range xs {\n",
        "        _ = Exported\n",
        "    }\n",
        "}\n",
        "func SelectAssign(ch chan int) {\n",
        "    select {\n",
        "    case Exported = <-ch:\n",
        "    }\n",
        "}\n",
        "func SelectDecl(ch chan int) {\n",
        "    select {\n",
        "    case Exported := <-ch:\n",
        "        _ = Exported\n",
        "    }\n",
        "}\n",
    );

    // Act & Assert: unexported lowercase refs never retain dot-imports
    assert_eq!(
        extract_deps(
            LanguageId::Go,
            src,
            Some("UnexportedOnly"),
            "UnexportedOnly"
        ),
        "call:localHelper"
    );
    // `=` assignments in `range` and `select` reference outer/dot-imported `Exported`
    assert_eq!(
        extract_deps(LanguageId::Go, src, Some("RangeAssign"), "RangeAssign"),
        "import:example.com/dotpkg"
    );
    assert_eq!(
        extract_deps(LanguageId::Go, src, Some("SelectAssign"), "SelectAssign"),
        "import:example.com/dotpkg"
    );
    // `:=` short declarations in `range` and `select` bind & shadow locally
    assert_eq!(
        extract_deps(LanguageId::Go, src, Some("RangeDecl"), "RangeDecl"),
        ""
    );
    assert_eq!(
        extract_deps(LanguageId::Go, src, Some("SelectDecl"), "SelectDecl"),
        ""
    );
}

#[test]
fn visible_local_frames_helpers_match_reference_visibility_rule_exhaustively() {
    use super::{
        LocalFrameKind, LocalImportFrame, has_visible_class_frame, visible_class_floor,
        visible_class_frame, visible_class_frame_mut, visible_local_frames_rev,
    };

    let kinds = [
        LocalFrameKind::Normal,
        LocalFrameKind::Class,
        LocalFrameKind::ClassOverlay,
        LocalFrameKind::TypeParam,
    ];
    let ref_is_visible = |frames: &[LocalImportFrame], idx: usize| -> bool {
        !matches!(
            frames[idx].kind,
            LocalFrameKind::Class | LocalFrameKind::ClassOverlay
        ) || frames[idx + 1..].iter().all(|f| {
            matches!(
                f.kind,
                LocalFrameKind::TypeParam | LocalFrameKind::ClassOverlay
            )
        })
    };

    for len in 0..=5usize {
        let total = 4usize.pow(u32::try_from(len).unwrap());
        for mask in 0..total {
            let mut frames: Vec<LocalImportFrame> = (0..len)
                .map(|i| {
                    let k = kinds[(mask >> (2 * i)) & 3];
                    LocalImportFrame {
                        class_origin_id: i,
                        kind: k,
                        ..LocalImportFrame::default()
                    }
                })
                .collect();

            let expected_rev_ids: Vec<usize> = (0..len)
                .rev()
                .filter(|&i| ref_is_visible(&frames, i))
                .collect();
            let actual_rev_ids: Vec<usize> = visible_local_frames_rev(&frames)
                .map(|f| f.class_origin_id)
                .collect();
            assert_eq!(actual_rev_ids, expected_rev_ids);

            let floor = visible_class_floor(&frames);
            for (idx, frame) in frames.iter().enumerate() {
                let floor_vis = idx >= floor
                    || !matches!(
                        frame.kind,
                        LocalFrameKind::Class | LocalFrameKind::ClassOverlay
                    );
                assert_eq!(floor_vis, ref_is_visible(&frames, idx));
            }

            let expected_cls_id = (0..len)
                .rev()
                .find(|&i| frames[i].kind == LocalFrameKind::Class && ref_is_visible(&frames, i));
            assert_eq!(has_visible_class_frame(&frames), expected_cls_id.is_some());
            assert_eq!(
                visible_class_frame(&frames).map(|f| f.class_origin_id),
                expected_cls_id
            );
            assert_eq!(
                visible_class_frame_mut(&mut frames).map(|f| f.class_origin_id),
                expected_cls_id
            );
        }
    }
}
