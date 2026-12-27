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
fn test_java_jls_pattern_scoping_across_or_and_compound_negations_and_guards() {
    // Arrange (Pass 38 #4): verify JLS §6.3.1 when_true/when_false & JLS §6.3.2.2 guard flow
    let src = concat!(
        "import static pkg.Data.s;\n",
        "import static pkg.Data.*;\n",
        "record Box(int s) {}\n",
        "class A {\n",
        "    int orPatThen(Object o, boolean f) { if ((o instanceof String s) || f) { return s.length(); } return 0; }\n",
        "    boolean orPatRhs(Object o) { return (o instanceof String s) || s.length() > 0; }\n",
        "    boolean negOrRhs(Object o) { return !(o instanceof String s) || s.length() > 0; }\n",
        "    int negatedAndThen(Object o, boolean f) { if (!((o instanceof String s) && f)) { return s.length(); } return 0; }\n",
        "    int doubleNegThen(Object o, boolean f) { if (!(!(o instanceof String s) || f)) { return s.length(); } return 0; }\n",
        "    int recOrThen(Object o, boolean f) { if ((o instanceof Box(int s)) || f) { return s; } return 0; }\n",
        "    int recDoubleNegThen(Object o, boolean f) { if (!(!(o instanceof Box(int s)) || f)) { return s; } return 0; }\n",
        "    int guardClause(Object o) { if (!(o instanceof String s)) { return 0; } return s.length(); }\n",
        "    int negatedTernary(Object o) { return !(o instanceof String s) ? 0 : s.length(); }\n",
        "}\n",
    );

    // Assert: NOT shadowed (s is NOT definitely matched) -> retains pkg.Data.s
    for sel in [
        "A.orPatThen",
        "A.orPatRhs",
        "A.negatedAndThen",
        "A.recOrThen",
    ] {
        let d = deps_of(src, sel);
        assert!(
            d.contains("import:static pkg.Data.s"),
            "{sel} falsely shadowed s: {d:?}"
        );
    }

    // Assert: shadowed (s IS definitely matched per JLS §6.3.1 / §6.3.2.2) -> no pkg.Data import
    for sel in [
        "A.negOrRhs",
        "A.doubleNegThen",
        "A.recDoubleNegThen",
        "A.guardClause",
        "A.negatedTernary",
    ] {
        let d = deps_of(src, sel);
        assert!(!d.contains("pkg.Data"), "{sel} failed to shadow s: {d:?}");
    }
}

#[test]
fn test_java_pass39_if_leaks_ternary_switch_guards_and_loops() {
    // Arrange (Pass 39 #23, #24, #25, #26)
    let src = concat!(
        "import static pkg.Data.s;\n",
        "import static pkg.Data.i;\n",
        "import static pkg.Data.*;\n",
        "class Flow {\n",
        "    int unbracedIf(Object o, boolean c) { if (c) if (!(o instanceof String s)) return 0; return s.length(); }\n",
        "    int elseIfLeak(Object o, boolean c) { if (c) return 1; else if (!(o instanceof String s)) return 0; return s.length(); }\n",
        "    int labeledIfBreak(Object o) { lbl: if (!(o instanceof String s)) break lbl; return s.length(); }\n",
        "    int labeledIfReturn(Object o) { lbl: if (!(o instanceof String s)) return 0; return s.length(); }\n",
        "    int labeledBlockBreak(Object o) { lbl: { if (!(o instanceof String s)) break lbl; return s.length(); } return 0; }\n",
        "    int ternaryOut(Object o, boolean c) { if (c ? (o instanceof String s) : false) { return s.length(); } return 0; }\n",
        "    int ternaryFalseOut(Object o, boolean c) { if (!(c ? true : (o instanceof String s))) { return s.length(); } return 0; }\n",
        "    int switchRuleGuard(Object o, Object x) { return switch (o) { case String s when x instanceof Integer i -> s.length() + i; default -> i; }; }\n",
        "    int switchRuleNextArm(Object o, Object x) { switch (o) { case String s when x instanceof Integer i -> { return s.length(); } default -> { return i; } } }\n",
        "    int switchGroupGuard(Object o, Object x) { switch (o) { case String s when x instanceof Integer i: return s.length() + i; default: return 0; } }\n",
        "    int switchGroupNextArm(Object o, Object x) { switch (o) { case String s when x instanceof Integer i: break; default: return i; } return 0; }\n",
        "    int whileAfter(Object o) { while (!(o instanceof String s)) {} return s.length(); }\n",
        "    int whileBreak(Object o, boolean c) { while (!(o instanceof String s)) { if (c) break; } return s.length(); }\n",
        "    int whileLabeledBreak(Object o, boolean c) { lbl: while (!(o instanceof String s)) { if (c) break lbl; } return s.length(); }\n",
        "    int whileOuterBreak(Object o, boolean c) { outer: { while (!(o instanceof String s)) { if (c) break outer; } return s.length(); } return 0; }\n",
        "    int whileInnerBreak(Object o, boolean c) { while (!(o instanceof String s)) { for (int j = 0; j < 2; j++) { if (c) break; } } return s.length(); }\n",
        "    int doAfter(Object o) { do {} while (!(o instanceof String s)); return s.length(); }\n",
        "    int doBreak(Object o, boolean c) { do { if (c) break; } while (!(o instanceof String s)); return s.length(); }\n",
        "    int doBodyRet(Object o) { do if (!(o instanceof String s)) return 0; while (s.length() > 0); return 1; }\n",
        "    int forAfter(Object o) { for (; !(o instanceof String s); ) {} return s.length(); }\n",
        "    int forBreak(Object o, boolean c) { for (; !(o instanceof String s); ) { if (c) break; } return s.length(); }\n",
        "    int forUpdateAndBody(Object o) { for (; o instanceof String s; s.hashCode()) { s.length(); } return 0; }\n",
        "    int forTrueDoesNotLeak(Object o) { for (; o instanceof String s; ) {} return s.length(); }\n",
        "}\n",
    );

    // Must NOT shadow (retains pkg.Data import)
    for sel in [
        "Flow.unbracedIf",
        "Flow.elseIfLeak",
        "Flow.labeledIfBreak",
        "Flow.ternaryOut",
        "Flow.ternaryFalseOut",
        "Flow.switchRuleNextArm",
        "Flow.switchGroupNextArm",
        "Flow.whileBreak",
        "Flow.whileLabeledBreak",
        "Flow.doBreak",
        "Flow.forBreak",
        "Flow.forTrueDoesNotLeak",
    ] {
        let d = deps_of(src, sel);
        assert!(d.contains("pkg.Data"), "{sel} falsely shadowed: {d:?}");
    }
    // Must shadow (no pkg.Data import)
    for sel in [
        "Flow.labeledIfReturn",
        "Flow.labeledBlockBreak",
        "Flow.switchGroupGuard",
        "Flow.whileAfter",
        "Flow.whileOuterBreak",
        "Flow.whileInnerBreak",
        "Flow.doAfter",
        "Flow.doBodyRet",
        "Flow.forAfter",
        "Flow.forUpdateAndBody",
    ] {
        let d = deps_of(src, sel);
        assert!(!d.contains("pkg.Data"), "{sel} failed to shadow: {d:?}");
    }
    let rule_guard = deps_of(src, "Flow.switchRuleGuard");
    assert!(!rule_guard.contains("pkg.Data.s"), "{rule_guard:?}");
    assert!(
        rule_guard.contains("import:static pkg.Data.i"),
        "{rule_guard:?}"
    );
}

#[test]
fn test_java_pass39_for_statement_pattern_binding_linear() {
    use std::fmt::Write as _;
    use std::time::{Duration, Instant};

    // #3: for_statement with M=100 pattern vars and K=200 update expressions must be linear & fast
    let mut dos = String::from("import static pkg.Data.*;\nclass ForDos {\n    void run(");
    for k in 0..100 {
        if k > 0 {
            dos.push_str(", ");
        }
        write!(dos, "Object o{k}").unwrap();
    }
    dos.push_str(") {\n        for (; ");
    for k in 0..100 {
        if k > 0 {
            dos.push_str(" && ");
        }
        write!(dos, "(o{k} instanceof String p{k})").unwrap();
    }
    dos.push_str("; ");
    for k in 0..200 {
        if k > 0 {
            dos.push_str(", ");
        }
        write!(dos, "p{}.hashCode()", k % 100).unwrap();
    }
    dos.push_str(") { p0.length(); }\n    }\n}\n");
    let start = Instant::now();
    let dos_deps = deps_of(&dos, "ForDos.run");
    let elapsed = start.elapsed();
    assert!(!dos_deps.contains("pkg.Data"), "{dos_deps:?}");
    assert!(elapsed < Duration::from_secs(5), "{elapsed:?}");
}

#[test]
fn test_java_pass40_labeled_if_non_trailing_break_prevents_false_pattern_shadowing() {
    // Arrange (Pass 40 #10): non-trailing `break lbl;` inside an abrupt-looking branch still
    // exits `lbl: if (...)` normally, so pattern variables must not leak after the `if`.
    let src = concat!(
        "import static pkg.Data.s;\n",
        "import static pkg.Data.*;\n",
        "class LblBreak {\n",
        "    int nonTrailing(Object o, boolean flag) { lbl: if (!(o instanceof String s)) { if (flag) break lbl; return 0; } return s.length(); }\n",
        "    int nestedBlock(Object o, boolean flag) { lbl: if (!(o instanceof String s)) { { if (flag) break lbl; } return 0; } return s.length(); }\n",
        "    int inLoop(Object o, boolean flag) { lbl: if (!(o instanceof String s)) { for (int j = 0; j < 2; j++) { if (flag) break lbl; } return 0; } return s.length(); }\n",
        "    int inSwitch(Object o, int k) { lbl: if (!(o instanceof String s)) { switch (k) { case 1: break lbl; } return 0; } return s.length(); }\n",
        "    int outerLabel(Object o, boolean flag) { outer: lbl: if (!(o instanceof String s)) { if (flag) break outer; return 0; } return s.length(); }\n",
        "    int elseBreak(Object o, boolean flag) { lbl: if (o instanceof String s) { return 0; } else { if (flag) break lbl; return 1; } return s.length(); }\n",
        "    int unlabeledLoopBreak(Object o, boolean flag) { lbl: if (!(o instanceof String s)) { while (flag) { break; } return 0; } return s.length(); }\n",
        "    int stringLiteral(Object o) { lbl: if (!(o instanceof String s)) { String msg = \"break lbl\"; return msg.length(); } return s.length(); }\n",
        "    int lambdaBreak(Object o) { lbl: if (!(o instanceof String s)) { Runnable r = () -> { break lbl; }; return 0; } return s.length(); }\n",
        "    int thenBreakOnly(Object o, boolean flag) { lbl: if (o instanceof String s) { if (flag) break lbl; return 0; } else { return 1; } return s.length(); }\n",
        "}\n",
    );

    // Must NOT shadow (retains pkg.Data import)
    for sel in [
        "LblBreak.nonTrailing",
        "LblBreak.nestedBlock",
        "LblBreak.inLoop",
        "LblBreak.inSwitch",
        "LblBreak.outerLabel",
        "LblBreak.elseBreak",
    ] {
        let d = deps_of(src, sel);
        assert!(d.contains("pkg.Data"), "{sel} falsely shadowed s: {d:?}");
    }
    // Must shadow (no pkg.Data import)
    for sel in [
        "LblBreak.unlabeledLoopBreak",
        "LblBreak.stringLiteral",
        "LblBreak.lambdaBreak",
        "LblBreak.thenBreakOnly",
    ] {
        let d = deps_of(src, sel);
        assert!(!d.contains("pkg.Data"), "{sel} failed to shadow s: {d:?}");
    }
}

#[test]
fn test_java_pass41_keyword_offset_prefilter_boundaries_and_scaling() {
    use std::fmt::Write as _;
    use std::time::{Duration, Instant};

    // Arrange (Pass 41 #12): boundary checks on `has_offset_in_range` + deep `&& true` / `while`
    // over a 2 MiB source buffer must use precomputed offsets in O(log K), not O(D * file_bytes).
    let offsets = [2usize, 10];
    assert!(super::has_offset_in_range(&offsets, 2..7, 5));
    assert!(!super::has_offset_in_range(&offsets, 2..6, 5));
    assert!(!super::has_offset_in_range(&offsets, 3..14, 5));
    assert!(super::has_offset_in_range(&offsets, 3..15, 5));
    assert!(!super::has_offset_in_range(&offsets, 0..0, 5));

    let mut src = format!(
        "// {}\nclass Prefilter {{\n    void run(boolean b) {{\n",
        "a".repeat(2 * 1024 * 1024)
    );
    src.push_str("        boolean x = ");
    for i in 0..200 {
        if i > 0 {
            src.push_str(" && ");
        }
        src.push_str("true");
    }
    src.push_str(";\n");
    for _ in 0..100 {
        src.push_str("        while (b) { }\n");
    }
    writeln!(src, "    }}\n}}").unwrap();
    let parsed = ParsedSource::new(
        LanguageId::Java,
        src.clone(),
        parse_source(LanguageId::Java, &src).unwrap(),
    );

    // Act
    let start = Instant::now();
    let _ = extract_from_tree_cached(
        &parsed,
        Some("Prefilter.run"),
        SliceKind::Deps,
        "Prefilter.run",
    )
    .unwrap();
    let elapsed = start.elapsed();

    // Assert
    let budget = if cfg!(debug_assertions) {
        Duration::from_secs(2)
    } else {
        Duration::from_millis(250)
    };
    assert!(
        elapsed < budget,
        "prefilter scan over 2 MiB source took too long: {elapsed:?} (budget {budget:?})"
    );
}
