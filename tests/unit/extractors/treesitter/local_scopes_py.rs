use crate::extractors::languages::{LanguageId, parse_source};
use crate::extractors::treesitter::{ParsedSource, extract_from_tree_cached};
use crate::models::SliceKind;

fn deps_of(src: &str, selector: &str) -> String {
    let tree = parse_source(LanguageId::Python, src).unwrap();
    let parsed = ParsedSource::new(LanguageId::Python, src.to_owned(), tree);
    extract_from_tree_cached(&parsed, Some(selector), SliceKind::Deps, selector)
        .unwrap()
        .canonical
}

#[test]
fn python_class_annotation_and_pep3110_except_preserve_outer_import() {
    let src = "\
from pkg import foo

class C:
    foo: int
    x = foo()
    try:
        pass
    except ValueError as foo:
        z = foo()
    y = foo()
    try:
        pass
    except* ValueError as foo:
        pass
    w = foo()
";
    let c_x = deps_of(src, "C.x");
    assert!(c_x.contains("import:pkg.foo"), "C.x: {c_x}");
    assert!(c_x.contains("call:pkg.foo"), "C.x: {c_x}");

    let c_y = deps_of(src, "C.y");
    assert!(c_y.contains("import:pkg.foo"), "C.y: {c_y}");
    assert!(c_y.contains("call:pkg.foo"), "C.y: {c_y}");

    let c_w = deps_of(src, "C.w");
    assert!(c_w.contains("import:pkg.foo"), "C.w: {c_w}");
    assert!(c_w.contains("call:pkg.foo"), "C.w: {c_w}");
}

#[test]
fn python_class_header_walrus_del_type_alias_and_pep695_shadow_imports() {
    let src = "\
from pkg import foo, Foo, T

class C:
    if (foo := make()):
        x = foo()
    type Foo = int
    y = Foo

def f():
    del foo
    return foo()

def g():
    type Foo = int
    return Foo

def h[T](x: T) -> T:
    return x

class Box[T]:
    def get(self, x: T) -> T:
        return x
";
    assert!(!deps_of(src, "C").contains("import:pkg.foo"));
    assert!(!deps_of(src, "C").contains("import:pkg.Foo"));
    assert!(!deps_of(src, "f").contains("import:pkg.foo"));
    assert!(!deps_of(src, "g").contains("import:pkg.Foo"));
    assert!(!deps_of(src, "h").contains("import:pkg.T"));
    assert!(!deps_of(src, "Box.get").contains("import:pkg.T"));
}

#[test]
fn python_lambda_fstring_lhs_walrus_pep695_defaults_class_headers_and_paren_ann() {
    // Arrange (Pass 37 #21, #22, #23, #33)
    let src = concat!(
        "from os import path\n",
        "import pkg, p1, p2, p3, p4, T, e1\n",
        "\n",
        "def lam_walrus():\n",
        "    return (lambda: ((path := lambda: 1), path()))()\n",
        "\n",
        "def walrus_sites(a):\n",
        "    s = f'{(pkg := 1)}'\n",
        "    a[p1 := 0] = 1\n",
        "    a[p2 := 0] += 1\n",
        "    del a[p3 := 0]\n",
        "    xs = [lambda x=(p4 := 1): x for _ in [1]]\n",
        "    return (s, pkg.run(), p1, p2, p3, p4, xs)\n",
        "\n",
        "def pep695_default[T](x: T = T):\n",
        "    return x\n",
        "\n",
        "class ClassHeaders:\n",
        "    def m[T](self, x=(pkg := 1)):\n",
        "        pass\n",
        "    try:\n",
        "        pass\n",
        "    except (e1 := ValueError):\n",
        "        pass\n",
        "    y = pkg\n",
        "    z = e1\n",
        "\n",
        "def paren_ann():\n",
        "    (pkg): int\n",
        "    return pkg\n",
    );

    // Act & Assert (#21): lambda body walrus shadows `os.path`
    let lam = deps_of(src, "lam_walrus");
    assert_eq!(lam, "call:path");

    // Act & Assert (#22): f-string, assignment/aug/del LHS, and comp lambda default walrus shadow imports
    let ws = deps_of(src, "walrus_sites");
    for forbidden in [
        "import:pkg",
        "import:p1",
        "import:p2",
        "import:p3",
        "import:p4",
        "call:pkg.run",
    ] {
        assert!(
            !ws.contains(forbidden),
            "walrus_sites leaked {forbidden}: {ws:?}"
        );
    }

    // Act & Assert (#23): PEP 695 default evaluates in enclosing scope; class def walrus shadows;
    // `except (e1 := ...)` is conditional so outer `e1` stays live.
    assert!(deps_of(src, "pep695_default").contains("import:T"));
    for sel in ["ClassHeaders", "ClassHeaders.y"] {
        let d = deps_of(src, sel);
        assert!(!d.contains("import:pkg"), "{sel} leaked pkg: {d:?}");
    }
    assert!(
        deps_of(src, "ClassHeaders.z").contains("import:e1"),
        "conditional except walrus must preserve outer e1"
    );

    // Act & Assert (#33): parenthesized annotation-only `(pkg): int` does NOT shadow `import pkg`
    assert_eq!(deps_of(src, "paren_ann"), "import:pkg");
}

#[test]
fn python_class_non_ident_annotation_walrus_and_self_referential_type_alias() {
    // Arrange (Pass 38 #8 & #9)
    let src = concat!(
        "import b, Alias, Bound\n",
        "a = [0]\n",
        "class C:\n",
        "    a[b := 0]: int\n",
        "    x = b\n",
        "    def m(self, p=b):\n",
        "        return p\n",
        "    type Alias = list[Alias]\n",
        "    type Bound[T: Bound] = list[T]\n",
    );

    // Act & Assert (#8): `a[b := 0]: int` binds `b` in class dict for subsequent attrs & method defaults
    assert_eq!(deps_of(src, "C.x"), "");
    assert_eq!(deps_of(src, "C.m"), "");

    // Act & Assert (#9): PEP 695 `type Alias = list[Alias]` shadows `Alias`/`Bound` in own bounds & RHS
    assert_eq!(deps_of(src, "C.Alias"), "");
    assert_eq!(deps_of(src, "C.Bound"), "");
    assert!(!deps_of(src, "C").contains("import:Alias"));
    assert!(!deps_of(src, "C").contains("import:Bound"));
}

#[test]
fn python_dotted_import_rebind_shadow_del_and_global_clear_children() {
    // Arrange & Act & Assert (#18)
    let mod_rebind = concat!(
        "import pkg.sub\n",
        "from other import x as pkg\n",
        "def f():\n",
        "    return pkg.sub\n",
    );
    let mod_deps = deps_of(mod_rebind, "f");
    assert!(!mod_deps.contains("pkg.sub"), "{mod_deps}");
    assert!(mod_deps.contains("import:other.x"), "{mod_deps}");

    let fn_rebind = concat!(
        "def g():\n",
        "    import pkg.sub\n",
        "    import other as pkg\n",
        "    return pkg.sub()\n",
        "def h():\n",
        "    import pkg.sub\n",
        "    import pkg.other\n",
        "    return pkg.sub\n",
    );
    let g_deps = deps_of(fn_rebind, "g");
    assert!(!g_deps.contains("call:pkg.sub"), "{g_deps}");
    assert!(g_deps.contains("call:other.sub"), "{g_deps}");
    assert!(g_deps.contains("import:other"), "{g_deps}");
    assert!(deps_of(fn_rebind, "h").contains("import:pkg.sub"));

    let cls_shadow = concat!(
        "import real as pkg\n",
        "class C:\n",
        "    import pkg.sub\n",
        "    pkg = 1\n",
        "    z = pkg.sub\n",
        "class DottedDel:\n",
        "    import pkg.sub\n",
        "    del pkg\n",
        "    z = pkg.sub\n",
        "class DottedGlobal:\n",
        "    import pkg.sub\n",
        "    global pkg\n",
        "    z = pkg.sub\n",
    );
    assert_eq!(deps_of(cls_shadow, "C.z"), "");
    let del_z = deps_of(cls_shadow, "DottedDel.z");
    assert!(!del_z.contains("pkg.sub"), "{del_z}");
    assert!(del_z.contains("real"), "{del_z}");
    let glb_z = deps_of(cls_shadow, "DottedGlobal.z");
    assert!(!glb_z.contains("pkg.sub"), "{glb_z}");
    assert!(glb_z.contains("real"), "{glb_z}");
}

#[test]
fn python_first_statement_class_members_keep_class_frame() {
    // Arrange (#19)
    let src = concat!(
        "import Alias, Bound, y\n",
        "class FirstStmtAlias:\n",
        "    type Alias = list[Alias]\n",
        "class FirstStmtBound:\n",
        "    type Bound[T: Bound] = list[T]\n",
        "class FirstStmtWalrus:\n",
        "    val = (y := 1) + y\n",
        "class FirstStmtDefWalrus:\n",
        "    def m(self, a=(y := 1), b=y):\n",
        "        return a + b\n",
    );

    // Act & Assert
    assert_eq!(deps_of(src, "FirstStmtAlias.Alias"), "");
    assert_eq!(deps_of(src, "FirstStmtBound.Bound"), "");
    assert_eq!(deps_of(src, "FirstStmtWalrus.val"), "");
    assert_eq!(deps_of(src, "FirstStmtDefWalrus.m"), "");
}

#[test]
fn python_class_walrus_in_assert_raise_for_lhs_and_forward_pep695_type_aliases() {
    // Arrange (#40)
    let src = concat!(
        "import x, y, z, Bar, ModX, ModG\n",
        "arr = [0]\n",
        "class ClassWalrusExtra:\n",
        "    assert (y := 1)\n",
        "    try:\n",
        "        raise ValueError(z := 2)\n",
        "    except ValueError:\n",
        "        pass\n",
        "    for arr[x := 0] in [1]:\n",
        "        pass\n",
        "    a = y\n",
        "    b = z\n",
        "    c = x\n",
        "class ForwardTypeAlias:\n",
        "    type MyAlias = Bar\n",
        "    Bar = str\n",
        "class ForwardDel:\n",
        "    type AfterDel = ModX\n",
        "    ModX = str\n",
        "    del ModX\n",
        "class ForwardGlobal:\n",
        "    global ModG\n",
        "    type AfterGlobal = ModG\n",
        "    ModG = str\n",
    );

    // Act & Assert
    assert_eq!(deps_of(src, "ClassWalrusExtra.a"), "");
    assert_eq!(deps_of(src, "ClassWalrusExtra.b"), "import:z");
    assert_eq!(deps_of(src, "ClassWalrusExtra.c"), "import:x");
    assert_eq!(deps_of(src, "ForwardTypeAlias.MyAlias"), "");
    assert!(!deps_of(src, "ForwardTypeAlias").contains("import:Bar"));
    assert_eq!(deps_of(src, "ForwardDel.AfterDel"), "import:ModX");
    assert_eq!(deps_of(src, "ForwardGlobal.AfterGlobal"), "import:ModG");
}

#[test]
fn python_def_global_with_local_import_uses_local_import() {
    let src = concat!(
        "import secret\n",
        "helper_mod = None\n",
        "def f():\n",
        "    global secret\n",
        "    import other_pkg as secret\n",
        "    return secret.run()\n",
        "def g():\n",
        "    global helper_mod\n",
        "    import other_pkg as helper_mod\n",
        "    return helper_mod.run()\n",
    );
    // #40: `global secret` + local `import other_pkg as secret` soundly retains both module
    // `secret` (via `Global`) and `other_pkg` (via `cond_imports`); `helper_mod` has no module
    // import so it emits only `other_pkg`.
    assert_eq!(
        deps_of(src, "f"),
        "call:other_pkg.run\ncall:secret.run\nimport:other_pkg\nimport:secret"
    );
    assert_eq!(deps_of(src, "g"), "call:other_pkg.run\nimport:other_pkg");
}

#[test]
fn python_large_class_uses_cached_timeline_near_linearly() {
    use std::fmt::Write as _;
    use std::time::Instant;

    // Arrange (#20): 3,000 methods in a single class on one ParsedSource
    let mut src = String::from("import helper\nclass BigCls:\n    helper = 1\n");
    for i in 0..3_000usize {
        writeln!(src, "    def m{i}(self, d=helper):\n        return d").unwrap();
    }
    let tree = parse_source(LanguageId::Python, &src).unwrap();
    let parsed = ParsedSource::new(LanguageId::Python, src, tree);

    // Act
    let start = Instant::now();
    for i in 0..3_000usize {
        let sel = format!("BigCls.m{i}");
        let got = extract_from_tree_cached(&parsed, Some(&sel), SliceKind::Deps, &sel).unwrap();
        assert_eq!(got.canonical, "", "method {sel} leaked external helper");
    }
    let elapsed = start.elapsed();

    // Assert
    assert!(
        elapsed.as_secs_f64() < 5.0,
        "3000 Python class methods took too long: {elapsed:?}"
    );
}

#[test]
fn python_class_with_4000_wildcards_and_1000_trivial_methods_extracts_fast() {
    use std::fmt::Write as _;
    use std::time::Instant;

    // Arrange (#5): 4,000 class wildcards x 1,000 trivial methods
    let mut src = String::from("class WildCls:\n    helper = 1\n");
    for i in 0..4_000usize {
        writeln!(src, "    from w{} import *", i % 500).unwrap();
    }
    for j in 0..1_000usize {
        writeln!(src, "    def m{j}(self, d=helper):\n        return d").unwrap();
    }
    src.push_str(
        "    def uses_unresolved(self, d=unknown_helper()):\n        return d\n    def body_isolated(self):\n        return unknown_helper()\n",
    );
    let tree = parse_source(LanguageId::Python, &src).unwrap();
    let parsed = ParsedSource::new(LanguageId::Python, src, tree);

    // Act
    let start = Instant::now();
    for j in 0..1_000usize {
        let sel = format!("WildCls.m{j}");
        let got = extract_from_tree_cached(&parsed, Some(&sel), SliceKind::Deps, &sel).unwrap();
        assert_eq!(got.canonical, "");
    }
    let elapsed = start.elapsed();
    let unresolved = extract_from_tree_cached(
        &parsed,
        Some("WildCls.uses_unresolved"),
        SliceKind::Deps,
        "WildCls.uses_unresolved",
    )
    .unwrap();
    let isolated = extract_from_tree_cached(
        &parsed,
        Some("WildCls.body_isolated"),
        SliceKind::Deps,
        "WildCls.body_isolated",
    )
    .unwrap();

    // Assert
    assert!(
        elapsed.as_secs_f64() < 8.0,
        "4,000 wildcards x 1,000 methods took too long: {elapsed:?}"
    );
    assert!(unresolved.canonical.contains("import:w0.*"));
    assert!(unresolved.canonical.contains("import:w499.*"));
    assert_eq!(isolated.canonical, "call:unknown_helper");
}

#[test]
fn python_class_deep_expressions_before_method_fail_closed_like_fn() {
    use crate::errors::ClaimLockError;
    use crate::extractors::languages::MAX_AST_DEPTH;
    use crate::models::IssueKind;

    // Arrange (#12)
    let depth = MAX_AST_DEPTH + 44;
    let deep_expr = format!("{}secret{}", "(".repeat(depth), ")".repeat(depth));
    let deep_tuple_lhs = format!("{}x{}", "(".repeat(depth), ",)".repeat(depth));
    let deep_pat = format!("{}x{}", "[".repeat(depth), "]".repeat(depth));
    let cases = [
        format!(
            "import secret\nclass C:\n    def before(self):\n        return 1\n    x = {deep_expr}\n    def m(self):\n        return secret\n"
        ),
        format!(
            "import secret\nclass C:\n    def before(self):\n        return 1\n    assert {deep_expr}\n    def m(self):\n        return secret\n"
        ),
        format!(
            "import secret\nclass C:\n    def before(self):\n        return 1\n    del {deep_expr}\n    def m(self):\n        return secret\n"
        ),
        format!(
            "import secret\nclass C:\n    def before(self):\n        return 1\n    for {deep_tuple_lhs} in [1]:\n        pass\n    def m(self):\n        return secret\n"
        ),
        format!(
            "import secret\nclass C:\n    def before(self):\n        return 1\n    match 1:\n        case {deep_pat}:\n            pass\n    def m(self):\n        return secret\n"
        ),
    ];

    // Act & Assert: `C.before` succeeds while `C.m` fails closed with MAX_AST_DEPTH limit
    for (idx, src) in cases.iter().enumerate() {
        let tree = parse_source(LanguageId::Python, src).unwrap();
        let parsed = ParsedSource::new(LanguageId::Python, src.clone(), tree);
        let before =
            extract_from_tree_cached(&parsed, Some("C.before"), SliceKind::Deps, "C.before");
        assert!(before.is_ok(), "case {idx}: C.before failed: {before:?}");

        let err =
            extract_from_tree_cached(&parsed, Some("C.m"), SliceKind::Deps, "C.m").unwrap_err();
        assert!(
            matches!(
                err,
                ClaimLockError::TargetResolution {
                    kind: IssueKind::Broken,
                    ref detail,
                    ..
                } if detail.contains("AST nesting depth exceeds limit of 256")
            ),
            "case {idx}: expected depth limit error for C.m, got {err:?}"
        );
    }
}

#[test]
fn test_local_scopes_py_pass42_class_global_del_vs_local_del_and_unused_global() {
    // #42 part 1: `global a; del a` inside class emits `import:a`, matching `def`.
    let class_global_del = "import a\nclass C:\n    global a\n    del a\n";
    let def_global_del = "import a\ndef f():\n    global a\n    del a\n";
    assert_eq!(deps_of(class_global_del, "C"), "import:a");
    assert_eq!(deps_of(def_global_del, "f"), "import:a");

    // Local `a = 1; del a` inside class still does NOT emit `import:a`.
    let class_local_del = "import a\nclass C:\n    a = 1\n    del a\n";
    assert_eq!(deps_of(class_local_del, "C"), "");

    // #42 part 2: unused `global x` inside `def` (and `nonlocal x`) does NOT emit `import:x`.
    let unused_global = "import x\ndef f():\n    global x\n    return 1\n";
    assert_eq!(deps_of(unused_global, "f"), "");
    assert_eq!(
        deps_of("import x\ndef f():\n    global x\n    return x\n", "f"),
        "import:x"
    );
}

#[test]
fn pass48_40_python_multi_imports_module_fn_global_and_nonlocal() {
    let src = concat!(
        "try:\n",
        "    import ujson as json\n",
        "except ImportError:\n",
        "    import json\n",
        "import real_mod as gsec\n",
        "\n",
        "def parse_mod(data):\n",
        "    return json.loads(data)\n",
        "\n",
        "def parse_local(data):\n",
        "    try:\n",
        "        import orjson as parser\n",
        "    except ImportError:\n",
        "        import stdjson as parser\n",
        "    return parser.loads(data)\n",
        "\n",
        "def f_global(cond):\n",
        "    global gsec\n",
        "    if cond:\n",
        "        import other_mod as gsec\n",
        "    return gsec.run()\n",
        "\n",
        "def f_nonlocal():\n",
        "    import real_nl as nsec\n",
        "    def inner(cond):\n",
        "        nonlocal nsec\n",
        "        if cond:\n",
        "            import other_nl as nsec\n",
        "        return nsec.run()\n",
        "    return inner\n",
    );

    assert_eq!(
        deps_of(src, "parse_mod"),
        "call:json.loads\ncall:ujson.loads\nimport:json\nimport:ujson"
    );
    assert_eq!(
        deps_of(src, "parse_local"),
        "call:orjson.loads\ncall:stdjson.loads\nimport:orjson\nimport:stdjson"
    );
    assert_eq!(
        deps_of(src, "f_global"),
        "call:other_mod.run\ncall:real_mod.run\nimport:other_mod\nimport:real_mod"
    );
    let nl = deps_of(src, "f_nonlocal");
    for expected in [
        "import:real_nl",
        "import:other_nl",
        "call:real_nl.run",
        "call:other_nl.run",
    ] {
        assert!(nl.contains(expected), "f_nonlocal missing {expected}: {nl}");
    }
}

#[test]
fn pass48_40_python_multi_imports_dotted_and_shadowed_controls() {
    let src = concat!(
        "try:\n",
        "    import ujson as json\n",
        "except ImportError:\n",
        "    import json\n",
        "try:\n",
        "    import a.b as dotted_alias\n",
        "except ImportError:\n",
        "    import c.d as dotted_alias\n",
        "try:\n",
        "    import pkg.sub\n",
        "except ImportError:\n",
        "    import alt_pkg as pkg\n",
        "try:\n",
        "    import rev_alt as rev_pkg\n",
        "except ImportError:\n",
        "    import rev_pkg.sub\n",
        "\n",
        "def f_dotted():\n",
        "    return (dotted_alias.run(), pkg.sub.go(), rev_pkg.sub.go())\n",
        "\n",
        "def f_shadowed_param(json):\n",
        "    return json.loads('x')\n",
        "\n",
        "def f_shadowed_local():\n",
        "    json = 1\n",
        "    return json.loads('x')\n",
    );

    let dotted = deps_of(src, "f_dotted");
    for expected in [
        "import:a.b",
        "import:c.d",
        "call:a.b.run",
        "call:c.d.run",
        "import:pkg.sub",
        "import:alt_pkg",
        "call:pkg.sub.go",
        "call:alt_pkg.sub.go",
        "import:rev_alt",
        "import:rev_pkg.sub",
        "call:rev_alt.sub.go",
        "call:rev_pkg.sub.go",
    ] {
        assert!(
            dotted.contains(expected),
            "f_dotted missing {expected}: {dotted}"
        );
    }
    assert_eq!(deps_of(src, "f_shadowed_param"), "call:*.loads");
    assert_eq!(deps_of(src, "f_shadowed_local"), "call:*.loads");
}
