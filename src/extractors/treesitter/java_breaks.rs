use std::sync::Arc;

use tree_sitter::Node;

use crate::errors::ClaimLockError;
use crate::extractors::languages::{MAX_AST_DEPTH, node_text};

use super::cache::ExtractionBudget;
use super::java_pattern_cache::{ESCAPING_LABEL_BYTES, EscapingBreaks, JavaPatternCache};
use super::java_patterns::{JavaKeywordOffsets, has_offset_in_range};

pub(super) fn stmt_label<'src>(
    node: Node<'_>,
    src: &'src [u8],
    budget: &mut ExtractionBudget,
    target_label: &str,
) -> Result<Option<&'src str>, ClaimLockError> {
    let mut cur = node.walk();
    for c in node.named_children(&mut cur) {
        budget.charge_visits(1, target_label)?;
        if c.kind() == "identifier" {
            let text = node_text(c, src).trim();
            return Ok((!text.is_empty()).then_some(text));
        }
    }
    Ok(None)
}

pub(super) struct BreakScanEnv<'a, 'src> {
    pub(super) src: &'src [u8],
    pub(super) kw: &'a JavaKeywordOffsets,
    pub(super) cache: &'a mut JavaPatternCache<'src>,
    pub(super) budget: &'a mut ExtractionBudget,
    pub(super) target_label: &'a str,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ScanKind {
    Break,
    Continue,
}

impl ScanKind {
    fn has_keyword(self, env: &BreakScanEnv<'_, '_>, node: Node<'_>) -> bool {
        match self {
            Self::Break => {
                has_offset_in_range(env.kw.break_kw(env.src), node.byte_range(), b"break".len())
            }
            Self::Continue => has_offset_in_range(
                env.kw.continue_kw(env.src),
                node.byte_range(),
                b"continue".len(),
            ),
        }
    }

    fn get_memo<'src>(
        self,
        cache: &JavaPatternCache<'src>,
        node_id: usize,
    ) -> Option<Arc<EscapingBreaks<'src>>> {
        match self {
            Self::Break => cache.get_escaping_breaks(node_id),
            Self::Continue => cache.get_escaping_continues(node_id),
        }
    }

    fn insert_memo<'src>(
        self,
        node_id: usize,
        val: Arc<EscapingBreaks<'src>>,
        env: &mut BreakScanEnv<'_, 'src>,
    ) -> Result<(), ClaimLockError> {
        match self {
            Self::Break => {
                env.cache
                    .insert_escaping_breaks(node_id, val, env.budget, env.target_label)
            }
            Self::Continue => {
                env.cache
                    .insert_escaping_continues(node_id, val, env.budget, env.target_label)
            }
        }
    }
}

#[derive(Clone, Copy)]
enum BreakKind<'src> {
    Normal,
    CatchUnlabeled,
    CatchLabel(Option<&'src str>),
}

enum BreakTask<'tree, 'src> {
    Eval(Node<'tree>, usize),
    Combine {
        node_id: usize,
        kind: BreakKind<'src>,
        count: usize,
    },
}

fn charge_labels_clone(
    len: usize,
    budget: &mut ExtractionBudget,
    target_label: &str,
) -> Result<(), ClaimLockError> {
    budget.charge_visits(len, target_label)?;
    budget.charge_bytes(
        size_of::<EscapingBreaks<'_>>().saturating_add(len.saturating_mul(ESCAPING_LABEL_BYTES)),
        target_label,
    )
}

fn insert_labels_charged<'src>(
    acc: &mut EscapingBreaks<'src>,
    src: &EscapingBreaks<'src>,
    budget: &mut ExtractionBudget,
    target_label: &str,
) -> Result<(), ClaimLockError> {
    budget.charge_visits(src.labels.len(), target_label)?;
    for &lbl in &src.labels {
        if acc.labels.insert(lbl) {
            budget.charge_bytes(ESCAPING_LABEL_BYTES, target_label)?;
        }
    }
    Ok(())
}

fn combine_child_breaks<'src>(
    items: impl Iterator<Item = Arc<EscapingBreaks<'src>>>,
    cache: &mut JavaPatternCache<'src>,
    budget: &mut ExtractionBudget,
    target_label: &str,
) -> Result<Arc<EscapingBreaks<'src>>, ClaimLockError> {
    let mut single: Option<Arc<EscapingBreaks<'src>>> = None;
    let mut merged: Option<EscapingBreaks<'src>> = None;
    for item in items {
        if item.overflow {
            return Ok(cache.overflow_breaks());
        }
        if item.is_empty() {
            continue;
        }
        if let Some(ref mut acc) = merged {
            acc.unlabeled |= item.unlabeled;
            insert_labels_charged(acc, &item, budget, target_label)?;
        } else if let Some(prev) = single.take() {
            charge_labels_clone(prev.labels.len(), budget, target_label)?;
            let mut acc = (*prev).clone();
            acc.unlabeled |= item.unlabeled;
            insert_labels_charged(&mut acc, &item, budget, target_label)?;
            merged = Some(acc);
        } else {
            single = Some(item);
        }
    }
    Ok(merged
        .map(Arc::new)
        .or(single)
        .unwrap_or_else(|| cache.empty_breaks()))
}

fn apply_break_filter<'src>(
    arc: Arc<EscapingBreaks<'src>>,
    kind: BreakKind<'src>,
    cache: &mut JavaPatternCache<'src>,
    budget: &mut ExtractionBudget,
    target_label: &str,
) -> Result<Arc<EscapingBreaks<'src>>, ClaimLockError> {
    if arc.overflow || arc.is_empty() {
        return Ok(arc);
    }
    match kind {
        BreakKind::CatchUnlabeled if arc.unlabeled => {
            if arc.labels.is_empty() {
                return Ok(cache.empty_breaks());
            }
            charge_labels_clone(arc.labels.len(), budget, target_label)?;
            let mut next = (*arc).clone();
            next.unlabeled = false;
            Ok(Arc::new(next))
        }
        BreakKind::CatchLabel(Some(lbl)) if arc.labels.contains(lbl) => {
            if arc.labels.len() == 1 && !arc.unlabeled {
                return Ok(cache.empty_breaks());
            }
            charge_labels_clone(arc.labels.len(), budget, target_label)?;
            let mut next = (*arc).clone();
            next.labels.remove(lbl);
            Ok(Arc::new(next))
        }
        _ => Ok(arc),
    }
}

fn eval_break_node<'tree, 'src>(
    node: Node<'tree>,
    depth: usize,
    scan: ScanKind,
    env: &mut BreakScanEnv<'_, 'src>,
    stack: &mut Vec<BreakTask<'tree, 'src>>,
) -> Result<Option<Arc<EscapingBreaks<'src>>>, ClaimLockError> {
    env.budget.charge_visits(1, env.target_label)?;
    if let Some(cached) = scan.get_memo(env.cache, node.id()) {
        return Ok(Some(cached));
    }
    if !scan.has_keyword(env, node) {
        return Ok(Some(memo_empty_breaks(node.id(), scan, env)?));
    }
    if depth >= MAX_AST_DEPTH {
        let ov = env.cache.overflow_breaks();
        scan.insert_memo(node.id(), Arc::clone(&ov), env)?;
        return Ok(Some(ov));
    }
    let kind = match node.kind() {
        "break_statement" => {
            return Ok(Some(if scan == ScanKind::Break {
                eval_break_stmt(node, scan, env)?
            } else {
                memo_empty_breaks(node.id(), scan, env)?
            }));
        }
        "continue_statement" => {
            return Ok(Some(if scan == ScanKind::Continue {
                eval_break_stmt(node, scan, env)?
            } else {
                memo_empty_breaks(node.id(), scan, env)?
            }));
        }
        "class_body"
        | "interface_body"
        | "enum_body"
        | "annotation_type_body"
        | "lambda_expression" => return Ok(Some(memo_empty_breaks(node.id(), scan, env)?)),
        "while_statement" | "do_statement" | "for_statement" | "enhanced_for_statement" => {
            BreakKind::CatchUnlabeled
        }
        // `switch` catches unlabeled `break` but not unlabeled `continue` (JLS §14.15/§14.16).
        "switch_expression" | "switch_statement" if scan == ScanKind::Break => {
            BreakKind::CatchUnlabeled
        }
        "labeled_statement" => {
            BreakKind::CatchLabel(stmt_label(node, env.src, env.budget, env.target_label)?)
        }
        _ => BreakKind::Normal,
    };
    push_break_children(node, depth, kind, scan, env, stack)
}

fn memo_empty_breaks<'src>(
    node_id: usize,
    scan: ScanKind,
    env: &mut BreakScanEnv<'_, 'src>,
) -> Result<Arc<EscapingBreaks<'src>>, ClaimLockError> {
    let empty = env.cache.empty_breaks();
    scan.insert_memo(node_id, Arc::clone(&empty), env)?;
    Ok(empty)
}

fn eval_break_stmt<'src>(
    node: Node<'_>,
    scan: ScanKind,
    env: &mut BreakScanEnv<'_, 'src>,
) -> Result<Arc<EscapingBreaks<'src>>, ClaimLockError> {
    let eb = match stmt_label(node, env.src, env.budget, env.target_label)? {
        Some(lbl) => EscapingBreaks::single_label(lbl),
        None => EscapingBreaks::unlabeled(),
    };
    env.budget.charge_bytes(
        size_of::<EscapingBreaks<'src>>()
            .saturating_add(eb.labels.len().saturating_mul(ESCAPING_LABEL_BYTES)),
        env.target_label,
    )?;
    let val = Arc::new(eb);
    scan.insert_memo(node.id(), Arc::clone(&val), env)?;
    Ok(val)
}

fn push_break_children<'tree, 'src>(
    node: Node<'tree>,
    depth: usize,
    kind: BreakKind<'src>,
    scan: ScanKind,
    env: &mut BreakScanEnv<'_, 'src>,
    stack: &mut Vec<BreakTask<'tree, 'src>>,
) -> Result<Option<Arc<EscapingBreaks<'src>>>, ClaimLockError> {
    let combine_idx = stack.len();
    stack.push(BreakTask::Combine {
        node_id: node.id(),
        kind,
        count: 0,
    });
    let mut cur = node.walk();
    for child in node.named_children(&mut cur) {
        env.budget.charge_visits(1, env.target_label)?;
        if scan.has_keyword(env, child) {
            stack.push(BreakTask::Eval(child, depth + 1));
        }
    }
    let count = stack.len() - (combine_idx + 1);
    if count == 0 {
        stack.truncate(combine_idx);
        return Ok(Some(memo_empty_breaks(node.id(), scan, env)?));
    }
    if let BreakTask::Combine {
        count: ref mut c, ..
    } = stack[combine_idx]
    {
        *c = count;
    }
    stack[combine_idx + 1..].reverse();
    Ok(None)
}

fn compute_escaping<'src>(
    root: Node<'_>,
    scan: ScanKind,
    env: &mut BreakScanEnv<'_, 'src>,
) -> Result<Arc<EscapingBreaks<'src>>, ClaimLockError> {
    let mut stack = vec![BreakTask::Eval(root, 0usize)];
    let mut results: Vec<Arc<EscapingBreaks<'src>>> = Vec::new();
    while let Some(task) = stack.pop() {
        match task {
            BreakTask::Eval(node, depth) => {
                if let Some(val) = eval_break_node(node, depth, scan, env, &mut stack)? {
                    results.push(val);
                }
            }
            BreakTask::Combine {
                node_id,
                kind,
                count,
            } => {
                let start = results.len().saturating_sub(count);
                let combined = combine_child_breaks(
                    results.drain(start..),
                    env.cache,
                    env.budget,
                    env.target_label,
                )?;
                let filtered =
                    apply_break_filter(combined, kind, env.cache, env.budget, env.target_label)?;
                scan.insert_memo(node_id, Arc::clone(&filtered), env)?;
                results.push(filtered);
            }
        }
    }
    Ok(results.pop().unwrap_or_else(|| env.cache.empty_breaks()))
}

pub(super) fn body_has_targeting_break(
    body: Node<'_>,
    target_labels: &[&str],
    match_unlabeled: bool,
    env: &mut BreakScanEnv<'_, '_>,
) -> Result<bool, ClaimLockError> {
    if (target_labels.is_empty() && !match_unlabeled) || !ScanKind::Break.has_keyword(env, body) {
        return Ok(false);
    }
    let eb = compute_escaping(body, ScanKind::Break, env)?;
    Ok(eb.matches(target_labels, match_unlabeled))
}

pub(super) fn body_has_targeting_continue(
    body: Node<'_>,
    target_labels: &[&str],
    env: &mut BreakScanEnv<'_, '_>,
) -> Result<bool, ClaimLockError> {
    if !ScanKind::Continue.has_keyword(env, body) {
        return Ok(false);
    }
    let ec = compute_escaping(body, ScanKind::Continue, env)?;
    Ok(ec.matches(target_labels, true))
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/treesitter/java_breaks.rs"]
mod tests;
