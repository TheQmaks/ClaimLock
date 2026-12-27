use tree_sitter::Node;

use crate::errors::ClaimLockError;
use crate::extractors::languages::{MAX_AST_DEPTH, node_text};

use super::cache::ExtractionBudget;
pub(super) use super::java_breaks::{BreakScanEnv, body_has_targeting_break};
use super::java_breaks::{body_has_targeting_continue, stmt_label};
use super::java_pattern_cache::JavaPatternCache;
use super::java_patterns::{JavaKeywordOffsets, first_non_comment_child};

pub(super) fn collect_direct_enclosing_labels<'src>(
    node: Node<'_>,
    src: &'src [u8],
    budget: &mut ExtractionBudget,
    target_label: &str,
) -> Result<Vec<&'src str>, ClaimLockError> {
    let mut labels = Vec::new();
    let mut cur = node;
    for _ in 0..MAX_AST_DEPTH {
        let Some(parent) = cur.parent() else {
            break;
        };
        if parent.kind() != "labeled_statement" {
            break;
        }
        budget.charge_visits(1, target_label)?;
        if let Some(text) = stmt_label(parent, src, budget, target_label)? {
            labels.push(text);
        }
        cur = parent;
    }
    Ok(labels)
}

fn is_constant_true(node: Node<'_>) -> bool {
    let mut cur = node;
    for _ in 0..MAX_AST_DEPTH {
        match cur.kind() {
            "true" => return true,
            "parenthesized_expression" => {
                let Some(inner) = first_non_comment_child(cur) else {
                    return false;
                };
                cur = inner;
            }
            _ => return false,
        }
    }
    false
}

fn switch_label_has_default(
    label_node: Node<'_>,
    src: &[u8],
    budget: &mut ExtractionBudget,
    target_label: &str,
) -> Result<bool, ClaimLockError> {
    let mut cur = label_node.walk();
    for c in label_node.children(&mut cur) {
        budget.charge_visits(1, target_label)?;
        if c.kind() == "default"
            || (c.kind() == "identifier" && node_text(c, src).trim() == "default")
        {
            return Ok(true);
        }
    }
    Ok(false)
}

enum AbruptTask<'tree> {
    Eval(Node<'tree>),
    CombineAnd {
        count: usize,
        memo_id: Option<usize>,
    },
    CombineOr {
        count: usize,
        memo_id: Option<usize>,
    },
}

struct AbruptCtx<'a, 'src> {
    src: &'src [u8],
    kw: &'a JavaKeywordOffsets,
    cache: &'a mut JavaPatternCache<'src>,
    budget: &'a mut ExtractionBudget,
    target_label: &'a str,
}

impl AbruptCtx<'_, '_> {
    fn eval_switch_rule<'tree>(
        &mut self,
        entry: Node<'tree>,
        has_default: &mut bool,
        stack: &mut Vec<AbruptTask<'tree>>,
    ) -> Result<bool, ClaimLockError> {
        let mut saw_label = false;
        let mut last_part = None;
        let mut ecur = entry.walk();
        for child in entry.named_children(&mut ecur) {
            self.budget.charge_visits(1, self.target_label)?;
            if matches!(child.kind(), "line_comment" | "block_comment") {
                continue;
            }
            if !saw_label && child.kind() == "switch_label" {
                saw_label = true;
                if !*has_default {
                    *has_default |=
                        switch_label_has_default(child, self.src, self.budget, self.target_label)?;
                }
            }
            last_part = Some(child);
        }
        let Some(arm) = last_part.filter(|c| c.kind() != "switch_label") else {
            return Ok(false);
        };
        stack.push(AbruptTask::Eval(arm));
        Ok(true)
    }

    fn scan_switch_group(
        &mut self,
        entry: Node<'_>,
        has_default: &mut bool,
    ) -> Result<(), ClaimLockError> {
        let mut ecur = entry.walk();
        for child in entry.named_children(&mut ecur) {
            self.budget.charge_visits(1, self.target_label)?;
            if child.kind() == "switch_label" && !*has_default {
                *has_default |=
                    switch_label_has_default(child, self.src, self.budget, self.target_label)?;
            }
        }
        Ok(())
    }

    fn push_last_switch_group<'tree>(
        &mut self,
        switch_id: usize,
        group: Node<'tree>,
        stack: &mut Vec<AbruptTask<'tree>>,
    ) -> Result<Option<bool>, ClaimLockError> {
        let group_idx = stack.len();
        stack.push(AbruptTask::CombineOr {
            count: 0,
            memo_id: Some(switch_id),
        });
        let mut gcur = group.walk();
        for child in group.named_children(&mut gcur) {
            self.budget.charge_visits(1, self.target_label)?;
            if !matches!(
                child.kind(),
                "line_comment" | "block_comment" | "switch_label"
            ) {
                stack.push(AbruptTask::Eval(child));
            }
        }
        let count = stack.len() - (group_idx + 1);
        if count == 0 {
            stack.truncate(group_idx);
            return Ok(Some(false));
        }
        stack[group_idx] = AbruptTask::CombineOr {
            count,
            memo_id: Some(switch_id),
        };
        stack[group_idx + 1..].reverse();
        Ok(None)
    }

    fn eval_switch<'tree>(
        &mut self,
        node: Node<'tree>,
        stack: &mut Vec<AbruptTask<'tree>>,
    ) -> Result<Option<bool>, ClaimLockError> {
        let Some(switch_body) = node.child_by_field_name("body") else {
            return Ok(Some(false));
        };
        let labels =
            collect_direct_enclosing_labels(node, self.src, self.budget, self.target_label)?;
        let mut b_env = BreakScanEnv {
            src: self.src,
            kw: self.kw,
            cache: self.cache,
            budget: self.budget,
            target_label: self.target_label,
        };
        if body_has_targeting_break(switch_body, &labels, true, &mut b_env)? {
            return Ok(Some(false));
        }
        let (mut has_default, mut has_rules, mut last_group) = (false, false, None);
        let combine_idx = stack.len();
        stack.push(AbruptTask::CombineAnd {
            count: 0,
            memo_id: Some(node.id()),
        });
        let mut cur = switch_body.walk();
        for entry in switch_body.named_children(&mut cur) {
            self.budget.charge_visits(1, self.target_label)?;
            if matches!(entry.kind(), "line_comment" | "block_comment") {
                continue;
            }
            match entry.kind() {
                "switch_rule" if last_group.is_none() => {
                    has_rules = true;
                    if !self.eval_switch_rule(entry, &mut has_default, stack)? {
                        stack.truncate(combine_idx);
                        return Ok(Some(false));
                    }
                }
                "switch_block_statement_group" if !has_rules => {
                    last_group = Some(entry);
                    self.scan_switch_group(entry, &mut has_default)?;
                }
                _ => {
                    stack.truncate(combine_idx);
                    return Ok(Some(false));
                }
            }
        }
        if !has_default || (!has_rules && last_group.is_none()) {
            stack.truncate(combine_idx);
            return Ok(Some(false));
        }
        if has_rules {
            let count = stack.len() - (combine_idx + 1);
            if count == 0 {
                stack.truncate(combine_idx);
                return Ok(Some(false));
            }
            stack[combine_idx] = AbruptTask::CombineAnd {
                count,
                memo_id: Some(node.id()),
            };
            stack[combine_idx + 1..].reverse();
            return Ok(None);
        }
        // Without unlabeled `break`, any earlier group that completes normally falls
        // through to the final statement group (JLS §14.22). `yield` targets an enclosing switch
        // expression, not a statement-position switch (JLS §14.21).
        stack.truncate(combine_idx);
        let Some(group) = last_group else {
            return Ok(Some(false));
        };
        self.push_last_switch_group(node.id(), group, stack)
    }

    fn eval_try<'tree>(
        &mut self,
        node: Node<'tree>,
        stack: &mut Vec<AbruptTask<'tree>>,
    ) -> Result<Option<bool>, ClaimLockError> {
        let mut cur = node.walk();
        let mut catches = Vec::new();
        let mut finally_body = None;
        for child in node.named_children(&mut cur) {
            self.budget.charge_visits(1, self.target_label)?;
            match child.kind() {
                "catch_clause" => {
                    catches.push(child.child_by_field_name("body").unwrap_or(child));
                }
                "finally_clause" => {
                    let mut fcur = child.walk();
                    let mut last = None;
                    for sub in child.named_children(&mut fcur) {
                        self.budget.charge_visits(1, self.target_label)?;
                        if !matches!(sub.kind(), "line_comment" | "block_comment") {
                            last = Some(sub);
                        }
                    }
                    finally_body = last;
                }
                _ => {}
            }
        }
        let body = node.child_by_field_name("body");
        if finally_body.is_none() && body.is_none() {
            return Ok(Some(false));
        }
        if let Some(fin) = finally_body {
            stack.push(AbruptTask::CombineOr {
                count: if body.is_some() { 2 } else { 1 },
                memo_id: Some(node.id()),
            });
            stack.push(AbruptTask::Eval(fin));
        }
        if let Some(try_body) = body {
            let and_count = 1 + catches.len();
            if finally_body.is_none() || and_count > 1 {
                stack.push(AbruptTask::CombineAnd {
                    count: and_count,
                    memo_id: finally_body.is_none().then_some(node.id()),
                });
            }
            for catch_body in catches.into_iter().rev() {
                stack.push(AbruptTask::Eval(catch_body));
            }
            stack.push(AbruptTask::Eval(try_body));
        }
        Ok(None)
    }

    fn eval_loop<'tree>(
        &mut self,
        node: Node<'tree>,
        stack: &mut Vec<AbruptTask<'tree>>,
    ) -> Result<Option<bool>, ClaimLockError> {
        let is_do = node.kind() == "do_statement";
        let is_infinite = match node.kind() {
            "for_statement" => node
                .child_by_field_name("condition")
                .is_none_or(is_constant_true),
            "while_statement" | "do_statement" => node
                .child_by_field_name("condition")
                .is_some_and(is_constant_true),
            _ => false,
        };
        if !is_infinite && !is_do {
            return Ok(Some(false));
        }
        let Some(body) = node.child_by_field_name("body") else {
            return Ok(Some(is_infinite));
        };
        let loop_labels =
            collect_direct_enclosing_labels(node, self.src, self.budget, self.target_label)?;
        let mut b_env = BreakScanEnv {
            src: self.src,
            kw: self.kw,
            cache: self.cache,
            budget: self.budget,
            target_label: self.target_label,
        };
        if body_has_targeting_break(body, &loop_labels, true, &mut b_env)? {
            return Ok(Some(false));
        }
        if is_infinite {
            return Ok(Some(true));
        }
        if body_has_targeting_continue(body, &loop_labels, &mut b_env)? {
            return Ok(Some(false));
        }
        // JLS §14.22: a `do` loop whose body cannot complete normally and contains no targeting
        // `break` or `continue` never evaluates its condition expression.
        stack.push(AbruptTask::CombineOr {
            count: 1,
            memo_id: Some(node.id()),
        });
        stack.push(AbruptTask::Eval(body));
        Ok(None)
    }

    fn eval_block<'tree>(
        &mut self,
        node: Node<'tree>,
        stack: &mut Vec<AbruptTask<'tree>>,
    ) -> Result<Option<bool>, ClaimLockError> {
        let idx = stack.len();
        stack.push(AbruptTask::CombineOr {
            count: 0,
            memo_id: Some(node.id()),
        });
        let mut cur = node.walk();
        for child in node.named_children(&mut cur) {
            self.budget.charge_visits(1, self.target_label)?;
            if !matches!(child.kind(), "line_comment" | "block_comment") {
                stack.push(AbruptTask::Eval(child));
            }
        }
        let count = stack.len() - (idx + 1);
        if count == 0 {
            stack.truncate(idx);
            return Ok(Some(false));
        }
        stack[idx] = AbruptTask::CombineOr {
            count,
            memo_id: Some(node.id()),
        };
        stack[idx + 1..].reverse();
        Ok(None)
    }

    fn eval_labeled<'tree>(
        &mut self,
        node: Node<'tree>,
        stack: &mut Vec<AbruptTask<'tree>>,
    ) -> Result<Option<bool>, ClaimLockError> {
        let mut cur = node.walk();
        let mut inner = None;
        for child in node.named_children(&mut cur) {
            self.budget.charge_visits(1, self.target_label)?;
            if !matches!(child.kind(), "line_comment" | "block_comment") {
                inner = Some(child);
            }
        }
        let Some(inner) = inner else {
            return Ok(Some(false));
        };
        if let Some(lbl) = stmt_label(node, self.src, self.budget, self.target_label)? {
            let mut b_env = BreakScanEnv {
                src: self.src,
                kw: self.kw,
                cache: self.cache,
                budget: self.budget,
                target_label: self.target_label,
            };
            if body_has_targeting_break(inner, &[lbl], false, &mut b_env)? {
                return Ok(Some(false));
            }
        }
        stack.push(AbruptTask::CombineOr {
            count: 1,
            memo_id: Some(node.id()),
        });
        stack.push(AbruptTask::Eval(inner));
        Ok(None)
    }

    fn step<'tree>(
        &mut self,
        node: Node<'tree>,
        stack: &mut Vec<AbruptTask<'tree>>,
    ) -> Result<Option<bool>, ClaimLockError> {
        self.budget.charge_visits(1, self.target_label)?;
        if let Some(cached) = self.cache.get_abrupt(node.id()) {
            return Ok(Some(cached));
        }
        match node.kind() {
            "return_statement" | "throw_statement" | "continue_statement" | "yield_statement"
            | "break_statement" => Ok(Some(true)),
            "block" => self.eval_block(node, stack),
            "labeled_statement" => self.eval_labeled(node, stack),
            "synchronized_statement" => {
                if let Some(body) = node.child_by_field_name("body") {
                    stack.push(AbruptTask::CombineOr {
                        count: 1,
                        memo_id: Some(node.id()),
                    });
                    stack.push(AbruptTask::Eval(body));
                    Ok(None)
                } else {
                    Ok(Some(false))
                }
            }
            "if_statement" => {
                let (Some(cons), Some(alt)) = (
                    node.child_by_field_name("consequence"),
                    node.child_by_field_name("alternative"),
                ) else {
                    return Ok(Some(false));
                };
                stack.push(AbruptTask::CombineAnd {
                    count: 2,
                    memo_id: Some(node.id()),
                });
                stack.push(AbruptTask::Eval(alt));
                stack.push(AbruptTask::Eval(cons));
                Ok(None)
            }
            "try_statement" | "try_with_resources_statement" => self.eval_try(node, stack),
            "switch_expression" | "switch_statement" => self.eval_switch(node, stack),
            "while_statement" | "for_statement" | "do_statement" => self.eval_loop(node, stack),
            _ => Ok(Some(false)),
        }
    }
}

pub(super) fn java_stmt_definitely_abrupt<'src>(
    orig_branch: Node<'_>,
    enclosing_if_labels: &[&str],
    src: &'src [u8],
    kw: &JavaKeywordOffsets,
    cache: &mut JavaPatternCache<'src>,
    budget: &mut ExtractionBudget,
    target_label: &str,
) -> Result<bool, ClaimLockError> {
    let mut ctx = AbruptCtx {
        src,
        kw,
        cache,
        budget,
        target_label,
    };
    let mut stack = vec![AbruptTask::Eval(orig_branch)];
    let mut results: Vec<bool> = Vec::new();
    while let Some(task) = stack.pop() {
        match task {
            AbruptTask::Eval(node) => {
                if let Some(val) = ctx.step(node, &mut stack)? {
                    ctx.cache
                        .insert_abrupt(node.id(), val, ctx.budget, ctx.target_label)?;
                    results.push(val);
                }
            }
            AbruptTask::CombineAnd { count, memo_id } => {
                let start = results.len().saturating_sub(count);
                let val = count > 0 && results.drain(start..).all(|b| b);
                if let Some(id) = memo_id {
                    ctx.cache
                        .insert_abrupt(id, val, ctx.budget, ctx.target_label)?;
                }
                results.push(val);
            }
            AbruptTask::CombineOr { count, memo_id } => {
                let start = results.len().saturating_sub(count);
                let val = results.drain(start..).any(|b| b);
                if let Some(id) = memo_id {
                    ctx.cache
                        .insert_abrupt(id, val, ctx.budget, ctx.target_label)?;
                }
                results.push(val);
            }
        }
    }
    if !results.pop().unwrap_or(false) {
        return Ok(false);
    }
    // `abrupt_memo` caches label-independent abruptness (`break` treated as abrupt); since
    // enclosing `if` labels only turn `break <lbl>` from abrupt to normal, checking for any
    // targeting break here is equivalent and keeps cache keys independent of label sets.
    let mut b_env = BreakScanEnv {
        src,
        kw,
        cache: ctx.cache,
        budget: ctx.budget,
        target_label,
    };
    Ok(!body_has_targeting_break(
        orig_branch,
        enclosing_if_labels,
        false,
        &mut b_env,
    )?)
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/treesitter/java_abrupt.rs"]
mod tests;
