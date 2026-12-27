use crate::extractors::languages::{LanguageId, parse_source};
use crate::extractors::treesitter::{ParsedSource, extract_from_tree_cached};
use crate::models::SliceKind;

fn deps_of(src: &str, sel: &str) -> String {
    let parsed = ParsedSource::new(
        LanguageId::Java,
        src.to_owned(),
        parse_source(LanguageId::Java, src).unwrap(),
    );
    extract_from_tree_cached(&parsed, Some(sel), SliceKind::Deps, sel)
        .unwrap()
        .canonical
}

#[test]
fn test_java_pass42_abrupt_completion_covers_jls_14_22_constructs() {
    // Arrange (Pass 42 #36): definitely-abrupt branches leak instanceof pattern vars after `if`,
    // whereas normal-completing or breakable branches must NOT leak them.
    let src = concat!(
        "import static pkg.Data.s;\n",
        "import static pkg.Data.*;\n",
        "class Abrupt {\n",
        "    int ifElse(Object o, boolean c) { if (!(o instanceof String s)) { if (c) return 0; else throw new RuntimeException(); } return s.length(); }\n",
        "    int ifNoElse(Object o, boolean c) { if (!(o instanceof String s)) { if (c) return 0; } return s.length(); }\n",
        "    int syncRet(Object o, Object lock) { if (!(o instanceof String s)) { synchronized (lock) { return 0; } } return s.length(); }\n",
        "    int tryCatchAll(Object o) { if (!(o instanceof String s)) { try { return 0; } catch (Exception e) { throw new RuntimeException(e); } } return s.length(); }\n",
        "    int tryCatchOpen(Object o) { if (!(o instanceof String s)) { try { return 0; } catch (Exception e) { } } return s.length(); }\n",
        "    int tryFinallyThrow(Object o) { if (!(o instanceof String s)) { try { } finally { throw new RuntimeException(); } } return s.length(); }\n",
        "    int twrRet(Object o, AutoCloseable r) { if (!(o instanceof String s)) { try (var x = r) { return 0; } catch (Exception e) { return 1; } } return s.length(); }\n",
        "    int labeledRet(Object o) { if (!(o instanceof String s)) { lbl: { return 0; } } return s.length(); }\n",
        "    int labeledBreak(Object o, boolean c) { if (!(o instanceof String s)) { lbl: { if (c) break lbl; return 0; } } return s.length(); }\n",
        "    int switchRuleAbrupt(Object o, int k) { if (!(o instanceof String s)) { switch (k) { case 1 -> throw new RuntimeException(); default -> { return 0; } } } return s.length(); }\n",
        "    int switchRuleNormal(Object o, int k) { if (!(o instanceof String s)) { switch (k) { case 1 -> { } default -> { return 0; } } } return s.length(); }\n",
        "    int switchGroupAbrupt(Object o, int k) { if (!(o instanceof String s)) { switch (k) { case 1: return 1; default: throw new RuntimeException(); } } return s.length(); }\n",
        "    int switchGroupNoDefault(Object o, int k) { if (!(o instanceof String s)) { switch (k) { case 1: return 1; case 2: return 2; } } return s.length(); }\n",
        "    int switchGroupBreak(Object o, int k) { if (!(o instanceof String s)) { switch (k) { case 1: break; default: return 0; } } return s.length(); }\n",
        "    int switchGroupFallthroughToDefault(Object o, int k) { if (!(o instanceof String s)) { switch (k) { case 1: k++; default: return 0; } } return s.length(); }\n",
        "    int switchYieldExpr(Object o, int k) { return switch (k) { case 1 -> { if (!(o instanceof String s)) yield 0; yield s.length(); } default -> 0; }; }\n",
        "    int switchExprNormalYield(Object o, int k) { if (!(o instanceof String s)) { int v = switch (k) { case 1 -> { yield 1; } default -> { throw new RuntimeException(); } }; } return s.length(); }\n",
        "    int whileTrue(Object o) { if (!(o instanceof String s)) { while (true) { } } return s.length(); }\n",
        "    int whileTrueParen(Object o) { if (!(o instanceof String s)) { while ((true)) { for (int j = 0; j < 2; j++) { break; } } } return s.length(); }\n",
        "    int whileTrueBreak(Object o, boolean c) { if (!(o instanceof String s)) { while (true) { if (c) break; } } return s.length(); }\n",
        "    int forInf(Object o) { if (!(o instanceof String s)) { for (;;) { } } return s.length(); }\n",
        "    int forInfBreak(Object o, boolean c) { if (!(o instanceof String s)) { for (;;) { if (c) break; } } return s.length(); }\n",
        "    int doWhileTrue(Object o) { if (!(o instanceof String s)) { do { } while (true); } return s.length(); }\n",
        "    int doWhileTrueBreak(Object o, boolean c) { if (!(o instanceof String s)) { do { if (c) break; } while (true); } return s.length(); }\n",
        "    int deepNestedBlocks(Object o) { if (!(o instanceof String s)) { {{{{{{{{{{ return 0; }}}}}}}}}} } return s.length(); }\n",
        "    int labeledWhileTrueBreak(Object o, boolean c) { if (!(o instanceof String s)) { lp: while (true) { if (c) break lp; } } return s.length(); }\n",
        "}\n",
    );

    // Must shadow `s` (definitely abrupt -> no `pkg.Data` import)
    for sel in [
        "Abrupt.ifElse",
        "Abrupt.syncRet",
        "Abrupt.tryCatchAll",
        "Abrupt.tryFinallyThrow",
        "Abrupt.twrRet",
        "Abrupt.labeledRet",
        "Abrupt.switchRuleAbrupt",
        "Abrupt.switchGroupAbrupt",
        "Abrupt.switchGroupFallthroughToDefault",
        "Abrupt.switchYieldExpr",
        "Abrupt.whileTrue",
        "Abrupt.whileTrueParen",
        "Abrupt.forInf",
        "Abrupt.doWhileTrue",
        "Abrupt.deepNestedBlocks",
    ] {
        let d = deps_of(src, sel);
        assert!(!d.contains("pkg.Data"), "{sel} failed to shadow s: {d:?}");
    }

    // Must NOT shadow `s` (may complete normally -> retains `pkg.Data` import)
    for sel in [
        "Abrupt.ifNoElse",
        "Abrupt.tryCatchOpen",
        "Abrupt.labeledBreak",
        "Abrupt.switchRuleNormal",
        "Abrupt.switchGroupNoDefault",
        "Abrupt.switchGroupBreak",
        "Abrupt.switchExprNormalYield",
        "Abrupt.whileTrueBreak",
        "Abrupt.forInfBreak",
        "Abrupt.doWhileTrueBreak",
        "Abrupt.labeledWhileTrueBreak",
    ] {
        let d = deps_of(src, sel);
        assert!(d.contains("pkg.Data"), "{sel} falsely shadowed s: {d:?}");
    }
}

fn build_valid_d240_src(depth: usize, cases: usize, last_arm: &str) -> String {
    use std::fmt::Write as _;

    let mut src = String::from(
        "import static pkg.Data.*;\nclass ValidD240 {\n    int f(Object o, int k) {\n        int x = 0;\n",
    );
    for i in 0..depth {
        writeln!(src, "        if (!(o instanceof String s{i}))").unwrap();
    }
    src.push_str("        switch (k) {\n");
    for c in 0..cases {
        writeln!(src, "            case {c}: x = {c};").unwrap();
    }
    writeln!(src, "            {last_arm}\n        }}").unwrap();
    for _ in 1..depth {
        src.push_str("        else return 0;\n");
    }
    src.push_str("        return s0.length() + x;\n    }\n}\n");
    src
}

fn collect_if_consequences(root: tree_sitter::Node<'_>) -> Vec<tree_sitter::Node<'_>> {
    let mut cur = root.walk();
    let mut branches = Vec::new();
    loop {
        let n = cur.node();
        if n.kind() == "if_statement"
            && let Some(cons) = n.child_by_field_name("consequence")
        {
            branches.push(cons);
        }
        if cur.goto_first_child() {
            continue;
        }
        while !cur.goto_next_sibling() {
            if !cur.goto_parent() {
                return branches;
            }
        }
    }
}

#[test]
fn test_java_pass43_valid_d240_switch_is_linear_and_memoized() {
    use std::time::{Duration, Instant};

    use super::java_stmt_definitely_abrupt;
    use crate::extractors::treesitter::cache::ExtractionBudget;
    use crate::extractors::treesitter::java_pattern_cache::JavaPatternCache;
    use crate::extractors::treesitter::java_patterns::JavaKeywordOffsets;

    // Arrange (Pass 43 #1): D=240 nested unbraced `if (!(o instanceof String s_i))` over a
    // 10,000-case `switch` must memoize abruptness in O(N) instead of O(D * N).
    let time_cap = if cfg!(debug_assertions) {
        Duration::from_millis(500)
    } else {
        Duration::from_millis(100)
    };
    for (name, last_arm, expect_shadow) in [
        ("abrupt", "default: return 0;", true),
        ("normal", "case 10000: x = 1;", false),
    ] {
        let src = build_valid_d240_src(240, 10_000, last_arm);
        let tree = parse_source(LanguageId::Java, &src).unwrap();
        let branches = collect_if_consequences(tree.root_node());
        assert_eq!(branches.len(), 240);
        let kw = JavaKeywordOffsets::default();
        let mut budget = ExtractionBudget::for_node(tree.root_node());
        let mut cache = JavaPatternCache::new();

        // Act
        let t_abrupt = Instant::now();
        for b in branches {
            let got = java_stmt_definitely_abrupt(
                b,
                &[],
                src.as_bytes(),
                &kw,
                &mut cache,
                &mut budget,
                "ValidD240.f",
            )
            .unwrap();
            assert_eq!(got, expect_shadow, "case={name}");
        }
        let abrupt_elapsed = t_abrupt.elapsed();
        let abrupt_visits = budget.visits();

        let parsed = ParsedSource::new(LanguageId::Java, src, tree);
        let deps =
            extract_from_tree_cached(&parsed, Some("ValidD240.f"), SliceKind::Deps, "ValidD240.f")
                .unwrap()
                .canonical;

        // Assert: O(N) visits (~50k instead of ~12M) and fast memoized completion
        assert!(
            abrupt_visits < 60_000,
            "case={name}: expected memoized O(N) visits, got {abrupt_visits}"
        );
        assert!(
            abrupt_elapsed < time_cap,
            "case={name}: abrupt analysis took {abrupt_elapsed:?} (cap {time_cap:?})"
        );
        assert_eq!(
            !deps.contains("pkg.Data"),
            expect_shadow,
            "case={name}: unexpected deps={deps:?}"
        );
    }
}

#[test]
fn test_java_pass43_abrupt_switch_groups_charge_extraction_budget() {
    use std::fmt::Write as _;

    use super::java_stmt_definitely_abrupt;
    use crate::extractors::treesitter::cache::ExtractionBudget;
    use crate::extractors::treesitter::java_pattern_cache::JavaPatternCache;
    use crate::extractors::treesitter::java_patterns::JavaKeywordOffsets;

    // Arrange (Pass 43 #1): 500 `switch_block_statement_group` entries must charge every visited
    // group (including the 499 discarded before `last_group`) and fail closed when budget is tight.
    let mut src = String::from("class S { int f(int k) { int x = 0; switch (k) {\n");
    for c in 0..500 {
        writeln!(src, "    case {c}: x = {c};").unwrap();
    }
    src.push_str("    default: return 0;\n} return x; } }");
    let tree = parse_source(LanguageId::Java, &src).unwrap();
    let mut cursor = tree.walk();
    let switch_node = loop {
        let n = cursor.node();
        if matches!(n.kind(), "switch_expression" | "switch_statement") {
            break n;
        }
        if cursor.goto_first_child() {
            continue;
        }
        while !cursor.goto_next_sibling() {
            assert!(cursor.goto_parent(), "switch node not found");
        }
    };
    let kw = JavaKeywordOffsets::default();
    let mut tight = ExtractionBudget::with_limits(200, 64 * 1024);
    let mut cache_tight = JavaPatternCache::new();
    let mut generous = ExtractionBudget::with_limits(100_000, 1024 * 1024);
    let mut cache_gen = JavaPatternCache::new();

    // Act
    let err = java_stmt_definitely_abrupt(
        switch_node,
        &[],
        src.as_bytes(),
        &kw,
        &mut cache_tight,
        &mut tight,
        "S.f",
    )
    .unwrap_err();
    let first = java_stmt_definitely_abrupt(
        switch_node,
        &[],
        src.as_bytes(),
        &kw,
        &mut cache_gen,
        &mut generous,
        "S.f",
    )
    .unwrap();
    let visits_after_first = generous.visits();
    let second = java_stmt_definitely_abrupt(
        switch_node,
        &[],
        src.as_bytes(),
        &kw,
        &mut cache_gen,
        &mut generous,
        "S.f",
    )
    .unwrap();

    // Assert
    assert!(err.to_string().contains("node visits"), "{err}");
    assert!(first);
    assert!(second);
    assert!(visits_after_first >= 500, "visits={visits_after_first}");
    assert_eq!(generous.visits(), visits_after_first + 1);
}

#[test]
fn test_java_pass45_case_null_default_and_switch_yield() {
    // Arrange (Pass 45 #41, #42): Java 21 `case null, default` counts as `default`, and
    // statement-position `switch` containing `yield` targets the enclosing switch expression.
    let src = concat!(
        "import static pkg.Data.*;\n",
        "class Abrupt45Switch {\n",
        "    int caseNullDefaultRuleAbrupt(Object o, Object k) {\n",
        "        if (!(o instanceof String s)) { switch (k) { case \"a\" -> { return 1; } case null, default -> { return 0; } } }\n",
        "        return s.length();\n",
        "    }\n",
        "    int caseNullDefaultGroupAbrupt(Object o, Object k) {\n",
        "        if (!(o instanceof String s)) { switch (k) { case \"a\": return 1; case null, default: throw new RuntimeException(); } }\n",
        "        return s.length();\n",
        "    }\n",
        "    int caseNullDefaultRuleNormal(Object o, Object k) {\n",
        "        if (!(o instanceof String s)) { switch (k) { case \"a\" -> { return 1; } case null, default -> { } } }\n",
        "        return s.length();\n",
        "    }\n",
        "    int stmtSwitchYieldAbrupt(Object o, int k) {\n",
        "        return switch (k) {\n",
        "            case 1 -> { if (!(o instanceof String s)) { switch (k) { default: yield 0; } } yield s.length(); }\n",
        "            default -> 0;\n",
        "        };\n",
        "    }\n",
        "    int stmtSwitchYieldAndReturn(Object o, int k) {\n",
        "        return switch (k) {\n",
        "            case 1 -> { if (!(o instanceof String s)) { switch (k) { case 1: yield 0; default: return 0; } } yield s.length(); }\n",
        "            default -> 0;\n",
        "        };\n",
        "    }\n",
        "    int stmtSwitchYieldWithNormalDefault(Object o, int k) {\n",
        "        return switch (k) {\n",
        "            case 1 -> { if (!(o instanceof String s)) { switch (k) { case 1: yield 0; default: { } } } yield s.length(); }\n",
        "            default -> 0;\n",
        "        };\n",
        "    }\n",
        "}\n",
    );

    // Act & Assert
    for sel in [
        "Abrupt45Switch.caseNullDefaultRuleAbrupt",
        "Abrupt45Switch.caseNullDefaultGroupAbrupt",
        "Abrupt45Switch.stmtSwitchYieldAbrupt",
        "Abrupt45Switch.stmtSwitchYieldAndReturn",
    ] {
        let d = deps_of(src, sel);
        assert!(!d.contains("pkg.Data"), "{sel} failed to shadow s: {d:?}");
    }
    for sel in [
        "Abrupt45Switch.caseNullDefaultRuleNormal",
        "Abrupt45Switch.stmtSwitchYieldWithNormalDefault",
    ] {
        let d = deps_of(src, sel);
        assert!(d.contains("pkg.Data"), "{sel} falsely shadowed s: {d:?}");
    }
}

#[test]
fn test_java_pass45_do_while_abrupt_body_and_targeting_continue() {
    // Arrange (Pass 45 #43): `do { ... } while (cond);` is abrupt when body is abrupt with no
    // targeting `break` or `continue`.
    let src = concat!(
        "import static pkg.Data.*;\n",
        "class Abrupt45Do {\n",
        "    int doAbrupt(Object o, boolean cond) {\n",
        "        if (!(o instanceof String s)) { do { return 0; } while (cond); }\n",
        "        return s.length();\n",
        "    }\n",
        "    int doAbruptFalseCond(Object o) {\n",
        "        if (!(o instanceof String s)) { do { return 0; } while (false); }\n",
        "        return s.length();\n",
        "    }\n",
        "    int doAbruptWithContinue(Object o, boolean flag, boolean cond) {\n",
        "        if (!(o instanceof String s)) { do { if (flag) continue; return 0; } while (cond); }\n",
        "        return s.length();\n",
        "    }\n",
        "    int doAbruptWithBreak(Object o, boolean flag, boolean cond) {\n",
        "        if (!(o instanceof String s)) { do { if (flag) break; return 0; } while (cond); }\n",
        "        return s.length();\n",
        "    }\n",
        "    int doAbruptWithInnerLoopContinue(Object o, boolean flag, boolean cond) {\n",
        "        if (!(o instanceof String s)) { do { for (int i = 0; i < 1; i++) { if (flag) continue; } return 0; } while (cond); }\n",
        "        return s.length();\n",
        "    }\n",
        "    int doAbruptWithOuterLabeledContinue(Object o, boolean flag, boolean cond) {\n",
        "        if (!(o instanceof String s)) { outer: do { inner: while (flag) { continue outer; } return 0; } while (cond); }\n",
        "        return s.length();\n",
        "    }\n",
        "    int doAbruptWithInnerLabeledContinue(Object o, boolean flag, boolean cond) {\n",
        "        if (!(o instanceof String s)) { outer: do { inner: while (flag) { continue inner; } return 0; } while (cond); }\n",
        "        return s.length();\n",
        "    }\n",
        "    int doAbruptWithSwitchContinue(Object o, int k, boolean cond) {\n",
        "        if (!(o instanceof String s)) { do { switch (k) { case 1: continue; default: return 0; } } while (cond); }\n",
        "        return s.length();\n",
        "    }\n",
        "}\n",
    );

    // Act & Assert
    for sel in [
        "Abrupt45Do.doAbrupt",
        "Abrupt45Do.doAbruptFalseCond",
        "Abrupt45Do.doAbruptWithInnerLoopContinue",
        "Abrupt45Do.doAbruptWithInnerLabeledContinue",
    ] {
        let d = deps_of(src, sel);
        assert!(!d.contains("pkg.Data"), "{sel} failed to shadow s: {d:?}");
    }
    for sel in [
        "Abrupt45Do.doAbruptWithContinue",
        "Abrupt45Do.doAbruptWithBreak",
        "Abrupt45Do.doAbruptWithOuterLabeledContinue",
        "Abrupt45Do.doAbruptWithSwitchContinue",
    ] {
        let d = deps_of(src, sel);
        assert!(d.contains("pkg.Data"), "{sel} falsely shadowed s: {d:?}");
    }
}
