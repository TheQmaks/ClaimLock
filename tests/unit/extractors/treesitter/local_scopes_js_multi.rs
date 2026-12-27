use super::*;

#[test]
fn test_js_multi_emit_cache_dedups_per_origin_key_and_suffix() {
    let mut cache = JsMultiEmitCache::default();

    // Idents are keyed by (origin, key)
    assert!(cache.mark_ident(JsMultiOrigin::Root, "db"));
    assert!(!cache.mark_ident(JsMultiOrigin::Root, "db"));
    assert!(cache.mark_ident(JsMultiOrigin::ScopeNode(42), "db"));
    assert!(!cache.mark_ident(JsMultiOrigin::ScopeNode(42), "db"));

    // Calls are keyed by (origin, key, suffix)
    assert!(cache.mark_call(JsMultiOrigin::Root, "db", None));
    assert!(!cache.mark_call(JsMultiOrigin::Root, "db", None));
    assert!(cache.mark_call(JsMultiOrigin::Root, "db", Some("run")));
    assert!(!cache.mark_call(JsMultiOrigin::Root, "db", Some("run")));
    assert!(cache.mark_call(JsMultiOrigin::Root, "db", Some("close")));
    assert!(cache.mark_call(JsMultiOrigin::ScopeNode(42), "db", None));
    assert!(cache.mark_call(JsMultiOrigin::ScopeNode(42), "db", Some("run")));
}

#[test]
fn test_js_multi_emit_charges_visits_once_per_expansion_and_fails_closed() {
    use std::collections::BTreeSet;

    use crate::extractors::languages::{LanguageId, parse_source};
    use crate::extractors::treesitter::ExtractionBudget;
    use crate::extractors::treesitter::ParsedSource;
    use crate::extractors::treesitter::deps_budget::DepAccum;

    let src = concat!(
        "var x = require('m0');\n",
        "if (c) { var x = require('m1'); }\n",
        "if (c) { var x = require('m2'); }\n",
        "if (c) { var x = require('m3'); }\n",
        "function use() { x(); x(); }\n",
    );
    let tree = parse_source(LanguageId::JavaScript, src).unwrap();
    let parsed = ParsedSource::new(LanguageId::JavaScript, src.to_owned(), tree);
    let lookup = parsed.import_lookup();

    // Collect both `call_expression` nodes `x()` inside `use`.
    let mut call_nodes = Vec::new();
    let mut stack = vec![parsed.root_node()];
    while let Some(n) = stack.pop() {
        if n.kind() == "call_expression"
            && n.child_by_field_name("function").is_some_and(|f| {
                f.kind() == "identifier" && f.utf8_text(src.as_bytes()).ok() == Some("x")
            })
        {
            call_nodes.push(n);
        }
        let mut cur = n.walk();
        stack.extend(n.children(&mut cur));
    }
    assert_eq!(call_nodes.len(), 2);

    // Budget smaller than `targets.len() == 4` fails closed before expanding.
    let mut small_budget = ExtractionBudget::with_limits(3, usize::MAX);
    let mut small_deps = BTreeSet::new();
    let mut small_acc = DepAccum::new(&parsed, "t", &mut small_budget, &mut small_deps);
    assert!(
        emit_js_multi_call_deps(call_nodes[0], src.as_bytes(), lookup, &mut small_acc.sink())
            .is_err()
    );
    assert!(small_deps.is_empty());

    // Generous budget charges `4` visits on first `x()` and `0` on second `x()`.
    let mut budget = ExtractionBudget::with_limits(100, usize::MAX);
    let mut deps = BTreeSet::new();
    {
        let mut acc = DepAccum::new(&parsed, "t", &mut budget, &mut deps);
        let mut sink = acc.sink();
        emit_js_multi_call_deps(call_nodes[0], src.as_bytes(), lookup, &mut sink).unwrap();
        emit_js_multi_call_deps(call_nodes[1], src.as_bytes(), lookup, &mut sink).unwrap();
    }
    assert_eq!(deps.len(), 4);
    assert_eq!(budget.visits(), 4);
}
