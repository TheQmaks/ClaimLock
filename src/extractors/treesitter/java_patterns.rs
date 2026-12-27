use std::ops::Range;
use std::sync::OnceLock;

use memchr::memmem;
use tree_sitter::Node;

use crate::errors::ClaimLockError;
use crate::extractors::languages::{MAX_AST_DEPTH, node_text};

use super::cache::ExtractionBudget;
use super::deps_budget::pop_parent;
use super::java_abrupt::{
    BreakScanEnv, body_has_targeting_break, collect_direct_enclosing_labels,
    java_stmt_definitely_abrupt,
};
pub(super) use super::java_pattern_cache::JavaPatternCache;
use super::java_pattern_cache::{JavaPatList, JavaPatternBindings};

/// Lazily computed sorted byte offsets for Java keyword prefilters so repeated checks run in
/// `O(log K)` per range instead of rescanning the source buffer.
#[derive(Debug, Default)]
pub(super) struct JavaKeywordOffsets {
    instanceof: OnceLock<Box<[usize]>>,
    break_kw: OnceLock<Box<[usize]>>,
    continue_kw: OnceLock<Box<[usize]>>,
}

impl JavaKeywordOffsets {
    fn instanceof(&self, src: &[u8]) -> &[usize] {
        self.instanceof
            .get_or_init(|| memmem::find_iter(src, b"instanceof").collect())
    }

    pub(super) fn break_kw(&self, src: &[u8]) -> &[usize] {
        self.break_kw
            .get_or_init(|| memmem::find_iter(src, b"break").collect())
    }

    pub(super) fn continue_kw(&self, src: &[u8]) -> &[usize] {
        self.continue_kw
            .get_or_init(|| memmem::find_iter(src, b"continue").collect())
    }
}

pub(super) fn has_offset_in_range(
    offsets: &[usize],
    range: Range<usize>,
    needle_len: usize,
) -> bool {
    if range.len() < needle_len {
        return false;
    }
    let idx = offsets.partition_point(|&pos| pos < range.start);
    offsets
        .get(idx)
        .is_some_and(|&pos| pos.saturating_add(needle_len) <= range.end)
}

pub(super) struct JavaChildPatternPlan {
    pub(super) child: [Option<(usize, usize, bool)>; 2],
    pub(super) scope_start: Option<(usize, usize, bool)>,
    pub(super) after_node: Option<(usize, bool)>,
}

pub(super) fn is_inside_java_instanceof_with_ancestors<'a>(
    mut node: Node<'a>,
    mut ancestors: Option<&[Node<'a>]>,
) -> bool {
    for _ in 0..MAX_AST_DEPTH {
        let (Some(p), rest) = pop_parent(node, ancestors) else {
            return false;
        };
        if p.kind() == "instanceof_expression" {
            return true;
        }
        if matches!(
            p.kind(),
            "record_pattern" | "record_pattern_body" | "record_pattern_component" | "type_pattern"
        ) {
            node = p;
            ancestors = rest;
        } else {
            return false;
        }
    }
    false
}

pub(super) fn first_non_comment_child(node: Node<'_>) -> Option<Node<'_>> {
    let mut cur = node.walk();
    node.named_children(&mut cur)
        .find(|c| !matches!(c.kind(), "line_comment" | "block_comment"))
}

fn collect_java_instanceof_pattern_vars<'src>(
    inst: Node<'_>,
    src: &'src [u8],
    budget: &mut ExtractionBudget,
    target_label: &str,
) -> Result<Vec<&'src str>, ClaimLockError> {
    let mut vars = Vec::new();
    if let Some(n) = inst.child_by_field_name("name") {
        let name = node_text(n, src).trim();
        if !name.is_empty() {
            vars.push(name);
        }
    }
    let Some(pat) = inst.child_by_field_name("pattern") else {
        return Ok(vars);
    };
    let mut stack = vec![(pat, 0usize)];
    while let Some((node, d)) = stack.pop() {
        budget.charge_visits(1, target_label)?;
        if d >= MAX_AST_DEPTH {
            continue;
        }
        match node.kind() {
            "type_pattern" | "record_pattern_component" => {
                let mut cur = node.walk();
                for c in node.children(&mut cur) {
                    if c.kind() == "identifier" {
                        let name = node_text(c, src).trim();
                        if !name.is_empty() {
                            vars.push(name);
                        }
                    } else if matches!(c.kind(), "record_pattern" | "type_pattern") {
                        stack.push((c, d + 1));
                    }
                }
            }
            "record_pattern" | "record_pattern_body" => {
                let mut cur = node.walk();
                for c in node.named_children(&mut cur) {
                    if matches!(
                        c.kind(),
                        "record_pattern"
                            | "record_pattern_body"
                            | "record_pattern_component"
                            | "type_pattern"
                    ) {
                        stack.push((c, d + 1));
                    }
                }
            }
            _ => {}
        }
    }
    Ok(vars)
}

fn is_java_pattern_expr_kind(kind: &str) -> bool {
    matches!(
        kind,
        "instanceof_expression"
            | "parenthesized_expression"
            | "unary_expression"
            | "binary_expression"
    )
}

fn expand_pattern_expr<'tree, 'src>(
    node: Node<'tree>,
    d: usize,
    src: &'src [u8],
    cache: &mut JavaPatternCache<'src>,
    stack: &mut Vec<(Node<'tree>, usize, bool)>,
    budget: &mut ExtractionBudget,
    target_label: &str,
) -> Result<(), ClaimLockError> {
    match node.kind() {
        "instanceof_expression" => {
            let vars = collect_java_instanceof_pattern_vars(node, src, budget, target_label)?;
            let when_true = JavaPatList::from_vec(vars, budget, target_label)?;
            cache.insert(
                node.id(),
                JavaPatternBindings {
                    when_true,
                    when_false: JavaPatList::default(),
                },
            );
        }
        "parenthesized_expression" => {
            if let Some(inner) = first_non_comment_child(node) {
                stack.push((node, d, true));
                stack.push((inner, d + 1, false));
            } else {
                cache.insert(node.id(), JavaPatternBindings::default());
            }
        }
        "unary_expression"
            if node
                .child_by_field_name("operator")
                .is_some_and(|op| op.kind() == "!") =>
        {
            if let Some(opnd) = node.child_by_field_name("operand") {
                stack.push((node, d, true));
                stack.push((opnd, d + 1, false));
            } else {
                cache.insert(node.id(), JavaPatternBindings::default());
            }
        }
        "binary_expression"
            if node
                .child_by_field_name("operator")
                .is_some_and(|op| matches!(op.kind(), "&&" | "||")) =>
        {
            stack.push((node, d, true));
            for field in ["right", "left"] {
                if let Some(c) = node.child_by_field_name(field) {
                    stack.push((c, d + 1, false));
                }
            }
        }
        _ => {
            cache.insert(node.id(), JavaPatternBindings::default());
        }
    }
    Ok(())
}

fn eval_java_pattern_bindings_inner<'src>(
    root: Node<'_>,
    src: &'src [u8],
    kw: &JavaKeywordOffsets,
    cache: &mut JavaPatternCache<'src>,
    budget: &mut ExtractionBudget,
    target_label: &str,
) -> Result<(), ClaimLockError> {
    if cache.contains_key(root.id()) || !is_java_pattern_expr_kind(root.kind()) {
        return Ok(());
    }
    if !has_offset_in_range(kw.instanceof(src), root.byte_range(), b"instanceof".len()) {
        cache.insert(root.id(), JavaPatternBindings::default());
        return Ok(());
    }
    let mut stack = vec![(root, 0usize, false)];
    while let Some((node, d, expanded)) = stack.pop() {
        budget.charge_visits(1, target_label)?;
        if cache.contains_key(node.id()) {
            continue;
        }
        if d >= MAX_AST_DEPTH {
            cache.insert(node.id(), JavaPatternBindings::default());
            continue;
        }
        if expanded {
            let bindings = combine_java_pattern_bindings(node, cache, budget, target_label)?;
            cache.insert(node.id(), bindings);
        } else {
            expand_pattern_expr(node, d, src, cache, &mut stack, budget, target_label)?;
        }
    }
    Ok(())
}

fn combine_java_pattern_bindings<'src>(
    node: Node<'_>,
    cache: &JavaPatternCache<'src>,
    budget: &mut ExtractionBudget,
    target_label: &str,
) -> Result<JavaPatternBindings<'src>, ClaimLockError> {
    match node.kind() {
        "parenthesized_expression" => {
            let (when_true, when_false) = cache.lookup_pair(first_non_comment_child(node));
            Ok(JavaPatternBindings {
                when_true,
                when_false,
            })
        }
        "unary_expression" => {
            let (t, f) = cache.lookup_pair(node.child_by_field_name("operand"));
            Ok(JavaPatternBindings {
                when_true: f,
                when_false: t,
            })
        }
        "binary_expression" => {
            let (lt, lf) = cache.lookup_pair(node.child_by_field_name("left"));
            let (rt, rf) = cache.lookup_pair(node.child_by_field_name("right"));
            if node
                .child_by_field_name("operator")
                .is_some_and(|op| op.kind() == "&&")
            {
                Ok(JavaPatternBindings {
                    when_true: JavaPatList::concat(&lt, &rt, budget, target_label)?,
                    when_false: JavaPatList::default(),
                })
            } else {
                Ok(JavaPatternBindings {
                    when_true: JavaPatList::default(),
                    when_false: JavaPatList::concat(&lf, &rf, budget, target_label)?,
                })
            }
        }
        _ => Ok(JavaPatternBindings::default()),
    }
}

fn eval_pattern_lens<'src>(
    expr: Node<'_>,
    src: &'src [u8],
    kw: &JavaKeywordOffsets,
    cache: &mut JavaPatternCache<'src>,
    budget: &mut ExtractionBudget,
    target_label: &str,
) -> Result<(usize, usize), ClaimLockError> {
    eval_java_pattern_bindings_inner(expr, src, kw, cache, budget, target_label)?;
    Ok(cache.get_lens(expr.id()))
}

fn plan_if_or_ternary<'src>(
    node: Node<'_>,
    src: &'src [u8],
    kw: &JavaKeywordOffsets,
    cache: &mut JavaPatternCache<'src>,
    budget: &mut ExtractionBudget,
    target_label: &str,
    plan: &mut JavaChildPatternPlan,
) -> Result<(), ClaimLockError> {
    let Some(cond) = node.child_by_field_name("condition") else {
        return Ok(());
    };
    let (true_len, false_len) = eval_pattern_lens(cond, src, kw, cache, budget, target_label)?;
    let cond_id = cond.id();
    let then_branch = node.child_by_field_name("consequence");
    let alt = node.child_by_field_name("alternative");
    let mut slot = 0usize;
    if let Some(c) = then_branch
        && true_len > 0
    {
        budget.charge_visits(true_len, target_label)?;
        plan.child[slot] = Some((c.id(), cond_id, true));
        slot += 1;
    }
    if let Some(a) = alt
        && false_len > 0
    {
        budget.charge_visits(false_len, target_label)?;
        plan.child[slot] = Some((a.id(), cond_id, false));
    }
    if node.kind() == "if_statement" && (true_len > 0 || false_len > 0) {
        let enclosing_labels = collect_direct_enclosing_labels(node, src, budget, target_label)?;
        let then_abrupt = then_branch
            .map(|b| {
                java_stmt_definitely_abrupt(
                    b,
                    &enclosing_labels,
                    src,
                    kw,
                    cache,
                    budget,
                    target_label,
                )
            })
            .transpose()?
            .unwrap_or(false);
        let alt_abrupt = alt
            .map(|b| {
                java_stmt_definitely_abrupt(
                    b,
                    &enclosing_labels,
                    src,
                    kw,
                    cache,
                    budget,
                    target_label,
                )
            })
            .transpose()?
            .unwrap_or(false);
        if then_abrupt && !alt_abrupt && false_len > 0 {
            budget.charge_visits(false_len, target_label)?;
            plan.after_node = Some((cond_id, false));
        } else if alt_abrupt && !then_abrupt && true_len > 0 {
            budget.charge_visits(true_len, target_label)?;
            plan.after_node = Some((cond_id, true));
        }
    }
    Ok(())
}

fn plan_switch_guard<'src>(
    node: Node<'_>,
    src: &'src [u8],
    kw: &JavaKeywordOffsets,
    cache: &mut JavaPatternCache<'src>,
    budget: &mut ExtractionBudget,
    target_label: &str,
    plan: &mut JavaChildPatternPlan,
) -> Result<(), ClaimLockError> {
    let mut cur = node.walk();
    let mut guard_expr = None;
    let mut first_body = None;
    for child in node.named_children(&mut cur) {
        if matches!(child.kind(), "line_comment" | "block_comment") {
            continue;
        }
        if child.kind() == "switch_label" {
            if guard_expr.is_none() {
                let mut lcur = child.walk();
                guard_expr = child
                    .named_children(&mut lcur)
                    .find(|c| c.kind() == "guard")
                    .and_then(first_non_comment_child);
            }
            continue;
        }
        if guard_expr.is_some() {
            first_body = Some(child);
            break;
        }
    }
    if let (Some(expr), Some(start)) = (guard_expr, first_body) {
        let (wt_len, _) = eval_pattern_lens(expr, src, kw, cache, budget, target_label)?;
        if wt_len > 0 {
            budget.charge_visits(wt_len, target_label)?;
            plan.scope_start = Some((start.id(), expr.id(), true));
        }
    }
    Ok(())
}

fn plan_loop_bindings<'src>(
    node: Node<'_>,
    src: &'src [u8],
    kw: &JavaKeywordOffsets,
    cache: &mut JavaPatternCache<'src>,
    budget: &mut ExtractionBudget,
    target_label: &str,
    plan: &mut JavaChildPatternPlan,
) -> Result<(), ClaimLockError> {
    let Some(cond) = node.child_by_field_name("condition") else {
        return Ok(());
    };
    let body = node.child_by_field_name("body");
    let (true_len, false_len) = eval_pattern_lens(cond, src, kw, cache, budget, target_label)?;
    let cond_id = cond.id();
    match node.kind() {
        "while_statement" => {
            if let Some(b) = body
                && true_len > 0
            {
                budget.charge_visits(true_len, target_label)?;
                plan.child[0] = Some((b.id(), cond_id, true));
            }
        }
        "for_statement" if true_len > 0 => {
            let mut cur = node.walk();
            let first_post_cond = node
                .children_by_field_name("update", &mut cur)
                .next()
                .or(body);
            if let Some(start) = first_post_cond {
                budget.charge_visits(true_len, target_label)?;
                plan.scope_start = Some((start.id(), cond_id, true));
            }
        }
        _ => {}
    }
    if false_len > 0 {
        let has_break = match body {
            Some(b) => {
                let loop_labels = collect_direct_enclosing_labels(node, src, budget, target_label)?;
                let mut b_env = BreakScanEnv {
                    src,
                    kw,
                    cache,
                    budget,
                    target_label,
                };
                body_has_targeting_break(b, &loop_labels, true, &mut b_env)?
            }
            None => false,
        };
        if !has_break {
            budget.charge_visits(false_len, target_label)?;
            plan.after_node = Some((cond_id, false));
        }
    }
    Ok(())
}

pub(super) fn plan_java_child_pattern_bindings<'src>(
    node: Node<'_>,
    src: &'src [u8],
    kw: &JavaKeywordOffsets,
    cache: &mut JavaPatternCache<'src>,
    budget: &mut ExtractionBudget,
    target_label: &str,
) -> Result<JavaChildPatternPlan, ClaimLockError> {
    let mut plan = JavaChildPatternPlan {
        child: [None, None],
        scope_start: None,
        after_node: None,
    };
    match node.kind() {
        "binary_expression" => {
            if let (Some(op), Some(left), Some(right)) = (
                node.child_by_field_name("operator"),
                node.child_by_field_name("left"),
                node.child_by_field_name("right"),
            ) && matches!(op.kind(), "&&" | "||")
            {
                let (true_len, false_len) =
                    eval_pattern_lens(left, src, kw, cache, budget, target_label)?;
                let is_and = op.kind() == "&&";
                let len = if is_and { true_len } else { false_len };
                if len > 0 {
                    budget.charge_visits(len, target_label)?;
                    plan.child[0] = Some((right.id(), left.id(), is_and));
                }
            }
        }
        "if_statement" | "ternary_expression" => {
            plan_if_or_ternary(node, src, kw, cache, budget, target_label, &mut plan)?;
        }
        "while_statement" | "do_statement" | "for_statement" => {
            plan_loop_bindings(node, src, kw, cache, budget, target_label, &mut plan)?;
        }
        "switch_rule" | "switch_block_statement_group" => {
            plan_switch_guard(node, src, kw, cache, budget, target_label, &mut plan)?;
        }
        _ => {}
    }
    Ok(plan)
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/treesitter/java_patterns.rs"]
mod tests;
