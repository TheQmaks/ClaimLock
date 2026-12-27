use std::fmt::Write as _;
use std::time::{Duration, Instant};

use crate::extractors::languages::{LanguageId, parse_source};
use crate::extractors::treesitter::cache::ExtractionBudget;
use crate::extractors::treesitter::java_abrupt::java_stmt_definitely_abrupt;
use crate::extractors::treesitter::java_pattern_cache::JavaPatternCache;
use crate::extractors::treesitter::java_patterns::JavaKeywordOffsets;
use crate::extractors::treesitter::{ParsedSource, extract_from_tree_cached};
use crate::models::SliceKind;

#[test]
fn test_java_pass44_labeled_d120_switch_with_inner_break_is_linear() {
    // Arrange (Pass 44 #8): D=120 nested labeled `if`s over a 5,000-case `switch` containing an
    // unrelated inner `for (...) break;` must memoize escaping breaks in O(N) instead of O(D*N).
    const D: usize = 120;
    const CASES: usize = 5_000;
    let mut src = String::from(
        "import static pkg.Data.*;\nclass LabeledD120 {\n    int f(Object o, int k) {\n        int x = 0;\n",
    );
    for i in 0..D {
        writeln!(src, "        L{i}: if (!(o instanceof String s{i}))").unwrap();
    }
    src.push_str("        switch (k) {\n");
    src.push_str("            case 0: for (int j = 0; j < 1; j++) break; x = 0;\n");
    for c in 1..CASES {
        writeln!(src, "            case {c}: x = {c};").unwrap();
    }
    src.push_str("            default: return 0;\n        }\n");
    for _ in 1..D {
        src.push_str("        else return 0;\n");
    }
    src.push_str("        return s0.length() + x;\n    }\n}\n");

    let tree = parse_source(LanguageId::Java, &src).unwrap();
    let kw = JavaKeywordOffsets::default();
    let mut budget = ExtractionBudget::for_node(tree.root_node());
    let mut cache = JavaPatternCache::new();
    let time_cap = if cfg!(debug_assertions) {
        Duration::from_millis(500)
    } else {
        Duration::from_millis(100)
    };

    // Act
    let (elapsed, visits) = {
        let mut cur = tree.walk();
        let mut labeled_ifs = Vec::new();
        loop {
            let n = cur.node();
            if n.kind() == "labeled_statement" {
                labeled_ifs.push(n);
            }
            if cur.goto_first_child() {
                continue;
            }
            while !cur.goto_next_sibling() {
                if !cur.goto_parent() {
                    break;
                }
            }
            if cur.node().kind() == "program" {
                break;
            }
        }
        assert_eq!(labeled_ifs.len(), D);
        let start = Instant::now();
        for (idx, node) in labeled_ifs.into_iter().enumerate() {
            let got = java_stmt_definitely_abrupt(
                node,
                &[],
                src.as_bytes(),
                &kw,
                &mut cache,
                &mut budget,
                "LabeledD120.f",
            )
            .unwrap();
            assert_eq!(got, idx > 0, "idx={idx}");
        }
        (start.elapsed(), budget.visits())
    };

    let parsed = ParsedSource::new(LanguageId::Java, src, tree);
    let deps = extract_from_tree_cached(
        &parsed,
        Some("LabeledD120.f"),
        SliceKind::Deps,
        "LabeledD120.f",
    )
    .unwrap()
    .canonical;

    // Assert: O(N) visits, fast execution, and `s0` remains shadowed (no `pkg.Data`)
    assert!(visits < 60_000, "expected O(N) visits, got {visits}");
    assert!(
        elapsed < time_cap,
        "labeled D=120 switch took {elapsed:?} (cap {time_cap:?})"
    );
    assert!(!deps.contains("pkg.Data"), "unexpected deps: {deps:?}");
}

#[test]
fn test_java_pass44_escaping_breaks_respect_catch_and_class_boundaries() {
    // Arrange (Pass 44 #8 correctness): labeled `break` escapes inner loops/switches until caught
    // by its matching label, never escapes anonymous classes/lambdas, and unlabeled `break` stops
    // at inner loops/switches.
    let src = concat!(
        "import static pkg.Data.*;\n",
        "class BreakBounds {\n",
        "    int outerLabelBreak(Object o, boolean c) {\n",
        "        outer: if (!(o instanceof String s)) {\n",
        "            inner: for (int i = 0; i < 1; i++) { if (c) break outer; }\n",
        "            return 0;\n",
        "        }\n",
        "        return s.length();\n",
        "    }\n",
        "    int caughtInnerLabel(Object o, boolean c) {\n",
        "        outer: if (!(o instanceof String s)) {\n",
        "            inner: { if (c) break inner; return 0; }\n",
        "            return 1;\n",
        "        }\n",
        "        return s.length();\n",
        "    }\n",
        "    int lambdaBreakDoesNotEscape(Object o) {\n",
        "        outer: if (!(o instanceof String s)) {\n",
        "            Runnable r = () -> { while (true) break; };\n",
        "            r.run();\n",
        "            return 0;\n",
        "        }\n",
        "        return s.length();\n",
        "    }\n",
        "}\n",
    );
    let parsed = ParsedSource::new(
        LanguageId::Java,
        src.to_owned(),
        parse_source(LanguageId::Java, src).unwrap(),
    );
    let deps = |sel: &str| {
        extract_from_tree_cached(&parsed, Some(sel), SliceKind::Deps, sel)
            .unwrap()
            .canonical
    };

    // Act & Assert
    assert!(deps("BreakBounds.outerLabelBreak").contains("pkg.Data"));
    assert!(!deps("BreakBounds.caughtInnerLabel").contains("pkg.Data"));
    assert!(!deps("BreakBounds.lambdaBreakDoesNotEscape").contains("pkg.Data"));
}

#[test]
fn test_java_pass45_200_nested_labels_20k_breaks_fail_closed_within_budget() {
    // Arrange (Pass 45 #2): D=200 nested labels (depth < MAX_AST_DEPTH=256) wrapping K=20,000
    // distinct `if (c) break X_j;` statements must charge BTreeSet cloning and memoization
    // footprints so ExtractionBudget fails closed instead of pinning O(D*K) uncharged memory.
    const D: usize = 200;
    const K: usize = 20_000;
    let mut src = String::from("class NestedBreakDos {\n    int f(boolean c) {\n");
    for i in 0..D {
        writeln!(src, "        X_{i}:").unwrap();
    }
    src.push_str("        {\n");
    for j in 0..K {
        writeln!(src, "            if (c) break X_{j};").unwrap();
    }
    src.push_str("        }\n        return 0;\n    }\n}\n");

    let tree = parse_source(LanguageId::Java, &src).unwrap();
    let kw = JavaKeywordOffsets::default();
    let mut budget = ExtractionBudget::for_node(tree.root_node());
    let mut cache = JavaPatternCache::new();
    let mut cur = tree.walk();
    let outer_labeled = loop {
        let n = cur.node();
        if n.kind() == "labeled_statement" {
            break n;
        }
        if cur.goto_first_child() {
            continue;
        }
        while !cur.goto_next_sibling() {
            assert!(cur.goto_parent(), "labeled_statement not found");
        }
    };

    // Act
    let mut b_env = super::BreakScanEnv {
        src: src.as_bytes(),
        kw: &kw,
        cache: &mut cache,
        budget: &mut budget,
        target_label: "NestedBreakDos.f",
    };
    let err =
        super::body_has_targeting_break(outer_labeled, &["X_200"], false, &mut b_env).unwrap_err();

    // Assert
    let msg = err.to_string();
    assert!(
        msg.contains("materialized bytes") || msg.contains("node visits"),
        "expected budget exhaustion error, got: {msg}"
    );
}

#[test]
fn test_java_pass45_break_filter_and_memo_charge_label_footprint() {
    use std::sync::Arc;

    use super::{BreakKind, ESCAPING_LABEL_BYTES, apply_break_filter, combine_child_breaks};
    use crate::extractors::treesitter::java_pattern_cache::EscapingBreaks;

    // Arrange
    let labels = ["L0", "L1", "L2", "L3", "L4", "L5", "L6", "L7"];
    let mut eb = EscapingBreaks::unlabeled();
    for lbl in labels {
        eb.labels.insert(lbl);
    }
    let arc = Arc::new(eb);
    let mut cache = JavaPatternCache::new();

    // Act & Assert: `apply_break_filter` charges visits and bytes before cloning.
    let mut tight_visits = ExtractionBudget::with_limits(labels.len() - 1, 1024 * 1024);
    let err_v = apply_break_filter(
        Arc::clone(&arc),
        BreakKind::CatchUnlabeled,
        &mut cache,
        &mut tight_visits,
        "t",
    )
    .err()
    .expect("expected budget visit error");
    assert!(err_v.to_string().contains("node visits"), "{err_v}");

    let mut tight_bytes = ExtractionBudget::with_limits(100, ESCAPING_LABEL_BYTES * 2);
    let err_b = apply_break_filter(
        Arc::clone(&arc),
        BreakKind::CatchLabel(Some("L0")),
        &mut cache,
        &mut tight_bytes,
        "t",
    )
    .err()
    .expect("expected budget byte error");
    assert!(err_b.to_string().contains("materialized bytes"), "{err_b}");

    // `combine_child_breaks` charges visits when iterating `item.labels`.
    let mut other = EscapingBreaks::default();
    other.labels.insert("R0");
    let mut tight_combine = ExtractionBudget::with_limits(labels.len() - 1, 1024 * 1024);
    let err_c = combine_child_breaks(
        [Arc::new(other), Arc::clone(&arc)].into_iter(),
        &mut cache,
        &mut tight_combine,
        "t",
    )
    .err()
    .expect("expected combine budget error");
    assert!(err_c.to_string().contains("node visits"), "{err_c}");

    // `insert_escaping_breaks` charges actual `labels.len()` memory footprint.
    let mut tight_memo = ExtractionBudget::with_limits(100, ESCAPING_LABEL_BYTES * 2);
    let err_m = cache
        .insert_escaping_breaks(1, arc, &mut tight_memo, "t")
        .unwrap_err();
    assert!(err_m.to_string().contains("materialized bytes"), "{err_m}");
}

#[test]
fn test_java_pass46_cont115_unbraced_do_loops_are_linear_and_memoized() {
    // Arrange (Pass 46 #4): D=115 nested `L{i}: do` (no inner `{}` braces) around an inner `for`
    // with unlabeled `continue` and N=18,000 statements must memoize escaping continues in O(N).
    const D: usize = 115;
    const N: usize = 18_000;
    let mut src = String::from(
        "import static pkg.Data.*;\nclass Cont115 {\n    int m(Object o, boolean cond) {\n        if (!(o instanceof String s))\n",
    );
    for i in 0..D {
        writeln!(src, "        L{i}: do").unwrap();
    }
    src.push_str(
        "        {\n            for (int j = 0; j < 1; j++) continue;\n            int x = 0;\n",
    );
    for _ in 0..N {
        src.push_str("            x += 1;\n");
    }
    src.push_str("            return x;\n        }\n");
    for _ in 0..D {
        src.push_str("        while (cond);\n");
    }
    src.push_str("        return s.length();\n    }\n}\n");

    let tree = parse_source(LanguageId::Java, &src).unwrap();
    let kw = JavaKeywordOffsets::default();
    let mut budget = ExtractionBudget::for_node(tree.root_node());
    let mut cache = JavaPatternCache::new();
    let (abrupt_visits, abrupt_elapsed) = {
        let mut cur = tree.walk();
        let mut targets = Vec::new();
        loop {
            let n = cur.node();
            if n.kind() == "do_statement" {
                targets.push(n);
            }
            if cur.goto_first_child() {
                continue;
            }
            while !cur.goto_next_sibling() {
                if !cur.goto_parent() {
                    break;
                }
            }
            if cur.node().kind() == "program" {
                break;
            }
        }
        assert_eq!(targets.len(), D);
        let t_abrupt = Instant::now();
        for node in targets {
            let got = java_stmt_definitely_abrupt(
                node,
                &[],
                src.as_bytes(),
                &kw,
                &mut cache,
                &mut budget,
                "Cont115.m",
            )
            .unwrap();
            assert!(got);
        }
        (budget.visits(), t_abrupt.elapsed())
    };

    let parsed = ParsedSource::new(LanguageId::Java, src, tree);
    let time_cap = if cfg!(debug_assertions) {
        Duration::from_millis(500)
    } else {
        Duration::from_millis(100)
    };

    // Act
    let deps = extract_from_tree_cached(&parsed, Some("Cont115.m"), SliceKind::Deps, "Cont115.m")
        .unwrap()
        .canonical;

    // Assert: O(N) memoized visits, fast abrupt analysis, and `s` is shadowed (no `pkg.Data`)
    assert!(
        abrupt_visits < 60_000,
        "expected O(N) visits, got {abrupt_visits}"
    );
    assert!(
        abrupt_elapsed < time_cap,
        "Cont115 abrupt analysis took {abrupt_elapsed:?} (cap {time_cap:?})"
    );
    assert!(!deps.contains("pkg.Data"), "unexpected deps: {deps:?}");
}

#[test]
fn test_java_pass46_200_nested_labels_20k_continues_fail_closed_within_budget() {
    // Arrange (Pass 46 #4): D=200 nested labels wrapping K=20,000 distinct `if (c) continue X_j;`
    // statements must charge BTreeSet cloning and memoization footprints just like `escaping_breaks`.
    const D: usize = 200;
    const K: usize = 20_000;
    let mut src = String::from("class NestedContinueDos {\n    int f(boolean c) {\n");
    for i in 0..D {
        writeln!(src, "        X_{i}:").unwrap();
    }
    src.push_str("        {\n");
    for j in 0..K {
        writeln!(src, "            if (c) continue X_{j};").unwrap();
    }
    src.push_str("        }\n        return 0;\n    }\n}\n");

    let tree = parse_source(LanguageId::Java, &src).unwrap();
    let kw = JavaKeywordOffsets::default();
    let mut budget = ExtractionBudget::for_node(tree.root_node());
    let mut cache = JavaPatternCache::new();
    let mut cur = tree.walk();
    let outer_labeled = loop {
        let n = cur.node();
        if n.kind() == "labeled_statement" {
            break n;
        }
        if cur.goto_first_child() {
            continue;
        }
        while !cur.goto_next_sibling() {
            assert!(cur.goto_parent(), "labeled_statement not found");
        }
    };

    // Act
    let mut env = super::BreakScanEnv {
        src: src.as_bytes(),
        kw: &kw,
        cache: &mut cache,
        budget: &mut budget,
        target_label: "NestedContinueDos.f",
    };
    let err = super::body_has_targeting_continue(outer_labeled, &["X_200"], &mut env).unwrap_err();

    // Assert
    let msg = err.to_string();
    assert!(
        msg.contains("materialized bytes") || msg.contains("node visits"),
        "expected budget exhaustion error, got: {msg}"
    );
}

#[test]
fn test_java_pass46_escaping_continues_respect_switch_loop_and_lambda_boundaries() {
    // Arrange (Pass 46 #4 correctness): `switch` does NOT catch unlabeled `continue`, inner loops
    // catch unlabeled `continue` only, labeled `continue` escapes inner loops until matching label,
    // and lambdas/anonymous classes block continue escape.
    let src = concat!(
        "import static pkg.Data.*;\n",
        "class ContBounds {\n",
        "    int switchDoesNotCatchContinue(Object o, int k, boolean c) {\n",
        "        if (!(o instanceof String s)) {\n",
        "            do { switch (k) { case 1: continue; default: return 0; } } while (c);\n",
        "        }\n",
        "        return s.length();\n",
        "    }\n",
        "    int lambdaContinueDoesNotEscape(Object o, boolean c) {\n",
        "        if (!(o instanceof String s)) {\n",
        "            do {\n",
        "                Runnable r = () -> { while (c) continue; };\n",
        "                r.run();\n",
        "                return 0;\n",
        "            } while (c);\n",
        "        }\n",
        "        return s.length();\n",
        "    }\n",
        "    int outerLabelContinueEscapesInnerDo(Object o, boolean c) {\n",
        "        if (!(o instanceof String s)) {\n",
        "            L0: do {\n",
        "                L1: do { if (c) continue L0; return 0; } while (c);\n",
        "            } while (c);\n",
        "        }\n",
        "        return s.length();\n",
        "    }\n",
        "    int innerLabelContinueCaughtLocally(Object o, boolean c) {\n",
        "        if (!(o instanceof String s)) {\n",
        "            L0: do {\n",
        "                L1: do { if (c) continue L1; return 0; } while (c);\n",
        "                return 1;\n",
        "            } while (c);\n",
        "        }\n",
        "        return s.length();\n",
        "    }\n",
        "}\n",
    );
    let parsed = ParsedSource::new(
        LanguageId::Java,
        src.to_owned(),
        parse_source(LanguageId::Java, src).unwrap(),
    );
    let deps = |sel: &str| {
        extract_from_tree_cached(&parsed, Some(sel), SliceKind::Deps, sel)
            .unwrap()
            .canonical
    };

    // Act & Assert
    assert!(deps("ContBounds.switchDoesNotCatchContinue").contains("pkg.Data"));
    assert!(!deps("ContBounds.lambdaContinueDoesNotEscape").contains("pkg.Data"));
    assert!(deps("ContBounds.outerLabelContinueEscapesInnerDo").contains("pkg.Data"));
    assert!(!deps("ContBounds.innerLabelContinueCaughtLocally").contains("pkg.Data"));
}
