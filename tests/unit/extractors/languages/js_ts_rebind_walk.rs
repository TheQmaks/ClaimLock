use super::super::js_ts_rebindings::{JsTarget, collect_js_rebindings};
use super::super::{LanguageId, parse_source};

#[test]
fn test_js_rebind_walk_static_this_subscripts_delete_and_block_shadows() {
    let src = concat!(
        "export class C {\n",
        "    static a = 1;\n",
        "    static b = (this.a = 2);\n",
        "    static { this['a'] = 3; }\n",
        "}\n",
        "C[`a`] = 4;\n",
        "delete C.a;\n",
        "export let x = 1;\n",
        "{ let x = 2; x = 3; }\n",
    );
    let tree = parse_source(LanguageId::TypeScript, src).unwrap();
    let mut out = Vec::new();
    collect_js_rebindings(tree.root_node(), src.as_bytes(), &mut out);
    let a_paths = out
        .iter()
        .filter(|(t, _)| matches!(t, JsTarget::Path(segs) if segs.iter().map(AsRef::as_ref).eq(["C", "a"])))
        .count();
    let x_idents = out
        .iter()
        .filter(|(t, _)| matches!(t, JsTarget::Ident("x")))
        .count();
    assert_eq!(a_paths, 4);
    assert_eq!(x_idents, 1);
}

#[test]
fn test_js_ts_pass46_simple_catch_allows_annex_b_hoist_while_destructuring_and_assigns_do_not() {
    let collect_idents = |lang: LanguageId, src: &str| -> Vec<String> {
        let tree = parse_source(lang, src).unwrap();
        let mut out = Vec::new();
        collect_js_rebindings(tree.root_node(), src.as_bytes(), &mut out);
        out.into_iter()
            .filter_map(|(t, _)| match t {
                JsTarget::Ident(s) | JsTarget::DestructuredDecl(s) => Some(s.to_owned()),
                JsTarget::Path(_) => None,
            })
            .collect()
    };

    // Simple-identifier catch (foo) allows inner Annex B block/if/switch `function foo()` hoisting
    for src in [
        "function foo() { return 1; }\ntry { throw 0; } catch (foo) { { function foo() { return 2; } } }\n",
        "function foo() { return 1; }\ntry { throw 0; } catch (foo) { if (cond) function foo() { return 2; } }\n",
        "function foo() { return 1; }\ntry { throw 0; } catch (foo) { switch (1) { case 1: function foo() { return 2; } } }\n",
    ] {
        let idents = collect_idents(LanguageId::JavaScript, src);
        assert_eq!(
            idents.iter().filter(|s| s.as_str() == "foo").count(),
            1,
            "simple catch should hoist inner Annex B fn: {src}"
        );
    }

    // TypeScript `catch (foo: unknown)` simple identifier also allows sloppy Annex B hoisting
    let ts_simple = "function foo() { return 1; }\ntry { throw 0; } catch (foo: unknown) { { function foo() { return 2; } } }\n";
    assert_eq!(
        collect_idents(LanguageId::TypeScript, ts_simple),
        vec!["foo"]
    );

    // Direct assignment, `var foo = 2` initializer, inner `let`, outer block `let`, and destructuring
    // `catch ({ bar })` / `catch ([baz])` MUST all remain suppressed.
    let suppressed = concat!(
        "function foo() { return 1; }\n",
        "function bar() { return 1; }\n",
        "function baz() { return 1; }\n",
        "function qux() { return 1; }\n",
        "try { throw 0; } catch (foo) { foo = 2; var foo = 3; }\n",
        "try { throw 0; } catch (foo) { { let foo = 3; { function foo() { return 2; } } } }\n",
        "{ let qux = 3; try { throw 0; } catch (qux) { { function qux() { return 2; } } } }\n",
        "try { throw { bar: 0 }; } catch ({ bar }) { { function bar() { return 2; } } }\n",
        "try { throw [0]; } catch ([baz]) { { function baz() { return 2; } } }\n",
    );
    assert!(
        collect_idents(LanguageId::JavaScript, suppressed).is_empty(),
        "unexpected rebindings in suppressed cases"
    );
}

#[test]
fn test_js_ts_pass47_annex_b_excludes_generators_and_async_functions() {
    use crate::extractors::treesitter::{ParsedSource, extract_from_tree_cached};
    use crate::models::SliceKind;

    let count_ident = |lang: LanguageId, src: &str, name: &str| -> usize {
        let tree = parse_source(lang, src).unwrap();
        let mut out = Vec::new();
        collect_js_rebindings(tree.root_node(), src.as_bytes(), &mut out);
        out.into_iter()
            .filter(|(t, _)| matches!(t, JsTarget::Ident(s) | JsTarget::DestructuredDecl(s) if *s == name))
            .count()
    };

    // Generators, async functions, and async generators are strictly block-scoped even in sloppy mode.
    for lang in [LanguageId::JavaScript, LanguageId::TypeScript] {
        for src in [
            "var f = 1; if (true) { function* f() { yield 2; } f = 99; }\n",
            "var f = 1; if (true) { async function f() {} f = 99; }\n",
            "var f = 1; if (true) { async function* f() { yield 2; } f = 99; }\n",
            "var f = 1; try { throw 0; } catch (f) { { function* f() {} f = 99; } }\n",
            "var f = 1; try { throw 0; } catch (f) { { async function f() {} f = 99; } }\n",
            "var f = 1; try { throw 0; } catch (f) { { async function* f() {} f = 99; } }\n",
            "var f = 1; switch (1) { case 1: function* f() {} f = 99; break; }\n",
            "var f = 1; switch (1) { case 1: async function f() {} f = 99; break; }\n",
        ] {
            assert_eq!(
                count_ident(lang, src, "f"),
                1,
                "{lang:?}: non-Annex-B block fn must not hoist or leak inner assign: {src}"
            );
        }

        // Assignment outside the block still rebinds outer `var f`.
        let outer_assign = "var f = 1; if (true) { function* f() { yield 2; } } f = 99;\n";
        assert_eq!(count_ident(lang, outer_assign, "f"), 2, "{lang:?}");

        // Positive control: synchronous non-generator `function f()` and `function async()` still hoist.
        let sync_hoist = "var f = 1; if (true) { function f() {} }\n";
        assert_eq!(count_ident(lang, sync_hoist, "f"), 2, "{lang:?}");
        let named_async = "var async = 1; if (true) { function async() {} }\n";
        assert_eq!(count_ident(lang, named_async, "async"), 2, "{lang:?}");
    }

    // End-to-end anchor lock on `var f = 1; if (true) { function* f() { yield 2; } }` must succeed.
    for src in [
        "var f = 1;\nif (true) { function* f() { yield 2; } }\n",
        "var f = 1;\nif (true) { async function f() {} }\n",
        "var f = 1;\nif (true) { async function* f() { yield 2; } }\n",
    ] {
        let tree = parse_source(LanguageId::JavaScript, src).unwrap();
        let parsed = ParsedSource::new(LanguageId::JavaScript, src.to_owned(), tree);
        let sig = extract_from_tree_cached(&parsed, Some("f"), SliceKind::Signature, "a.js#f")
            .unwrap_or_else(|e| panic!("expected locked `f` for {src}: {e}"));
        assert!(sig.canonical.contains('f'), "{}", sig.canonical);
    }
}

#[test]
fn test_js_ts_pass48_sole_labeled_fn_inside_block_triggers_annex_b_rebinding() {
    use crate::errors::ClaimLockError;
    use crate::extractors::treesitter::{ParsedSource, extract_from_tree_cached};
    use crate::models::{IssueKind, SliceKind};

    // #34: sole unlabeled-terminator `L: function f() {}` in sloppy-mode block must trigger AmbiguousTarget
    for lang in [LanguageId::JavaScript, LanguageId::TypeScript] {
        for src in [
            "var f = 1;\nif (true) {\n  L: function f() { return 2; }\n}\n",
            "var f = 1;\n{ L: function f() { return 2; } }\n",
            "var f = 1;\nif (false) {} else {\n  L: function f() { return 2; }\n}\n",
            "var f = 1;\ntry { throw 0; } catch (f) {\n  { L: function f() { return 2; } }\n}\n",
        ] {
            let tree = parse_source(lang, src).unwrap();
            let parsed = ParsedSource::new(lang, src.to_owned(), tree);
            let err = extract_from_tree_cached(&parsed, Some("f"), SliceKind::Value, "a.js#f")
                .unwrap_err();
            assert!(
                matches!(
                    err,
                    ClaimLockError::TargetResolution {
                        kind: IssueKind::AmbiguousTarget,
                        ..
                    }
                ),
                "{lang:?}: expected AmbiguousTarget for:\n{src}\ngot: {err:?}"
            );
        }
    }

    // Negative controls: real object literals, parenthesized objects, strict mode, async/gen, lexical, destructured catch
    for src in [
        "var f = 1;\nconst o = { L: function f() { return 2; } };\n",
        "var f = 1;\nif (true) { ({ L: function f() { return 2; } }) }\n",
        "\"use strict\";\nvar f = 1;\nif (true) {\n  L: function f() { return 2; }\n}\n",
        "var f = 1;\nif (true) {\n  L: async function f() { return 2; }\n}\n",
        "var f = 1;\nif (true) {\n  L: function* f() { yield 2; }\n}\n",
        "const f = 1;\nif (true) {\n  L: function f() { return 2; }\n}\n",
        "var f = 1;\ntry { throw { f: 0 }; } catch ({ f }) {\n  { L: function f() { return 2; } }\n}\n",
    ] {
        let tree = parse_source(LanguageId::JavaScript, src).unwrap();
        let parsed = ParsedSource::new(LanguageId::JavaScript, src.to_owned(), tree);
        let val = extract_from_tree_cached(&parsed, Some("f"), SliceKind::Value, "a.js#f")
            .unwrap_or_else(|e| panic!("expected locked `f` for:\n{src}\nerr: {e}"));
        assert_eq!(val.canonical, "1", "for:\n{src}");
    }
}
