use std::collections::hash_map::Entry;
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use tree_sitter::Node;

use crate::errors::ClaimLockError;

use super::cache::ExtractionBudget;

enum JavaPatNode<'src> {
    Leaf(Box<[&'src str]>),
    Concat {
        left: Arc<Self>,
        right: Arc<Self>,
        len: usize,
    },
}

impl JavaPatNode<'_> {
    const fn len(&self) -> usize {
        match self {
            Self::Leaf(names) => names.len(),
            Self::Concat { len, .. } => *len,
        }
    }
}

/// Persistent O(1)-concatenation list of borrowed pattern binding names so left-leaning `&&`/`||`
/// spines avoid `O(L * M)` slice duplication and keep DFS stack events constant-sized.
#[derive(Clone, Default)]
pub(super) struct JavaPatList<'src>(Option<Arc<JavaPatNode<'src>>>);

impl<'src> JavaPatList<'src> {
    pub(super) fn from_vec(
        names: Vec<&'src str>,
        budget: &mut ExtractionBudget,
        target_label: &str,
    ) -> Result<Self, ClaimLockError> {
        if names.is_empty() {
            return Ok(Self::default());
        }
        let slice = names.into_boxed_slice();
        let bytes =
            size_of::<JavaPatNode<'src>>().saturating_add(size_of_val::<[&'src str]>(&slice));
        budget.charge_bytes(bytes, target_label)?;
        Ok(Self(Some(Arc::new(JavaPatNode::Leaf(slice)))))
    }

    pub(super) fn concat(
        left: &Self,
        right: &Self,
        budget: &mut ExtractionBudget,
        target_label: &str,
    ) -> Result<Self, ClaimLockError> {
        match (&left.0, &right.0) {
            (None, _) => Ok(right.clone()),
            (_, None) => Ok(left.clone()),
            (Some(l), Some(r)) => {
                budget.charge_bytes(size_of::<JavaPatNode<'src>>(), target_label)?;
                Ok(Self(Some(Arc::new(JavaPatNode::Concat {
                    left: Arc::clone(l),
                    right: Arc::clone(r),
                    len: l.len().saturating_add(r.len()),
                }))))
            }
        }
    }

    pub(super) fn len(&self) -> usize {
        self.0.as_ref().map_or(0, |n| n.len())
    }

    pub(super) fn visit_each(&self, mut f: impl FnMut(&'src str)) {
        let Some(root) = self.0.as_ref() else {
            return;
        };
        let mut stack = vec![root.as_ref()];
        while let Some(node) = stack.pop() {
            match node {
                JavaPatNode::Leaf(names) => {
                    for &name in names {
                        f(name);
                    }
                }
                JavaPatNode::Concat { left, right, .. } => {
                    stack.push(right.as_ref());
                    stack.push(left.as_ref());
                }
            }
        }
    }
}

#[derive(Default)]
pub(super) struct JavaPatternBindings<'src> {
    pub(super) when_true: JavaPatList<'src>,
    pub(super) when_false: JavaPatList<'src>,
}

pub(super) const ESCAPING_LABEL_BYTES: usize = size_of::<&str>().saturating_mul(4);

/// Summary of `break` statements that escape a Java AST subtree without being caught inside it.
#[derive(Clone, Default)]
pub(super) struct EscapingBreaks<'src> {
    pub(super) unlabeled: bool,
    pub(super) overflow: bool,
    pub(super) labels: BTreeSet<&'src str>,
}

impl<'src> EscapingBreaks<'src> {
    pub(super) fn is_empty(&self) -> bool {
        !self.unlabeled && !self.overflow && self.labels.is_empty()
    }

    pub(super) fn matches(&self, target_labels: &[&str], match_unlabeled: bool) -> bool {
        self.overflow
            || (match_unlabeled && self.unlabeled)
            || target_labels.iter().any(|lbl| self.labels.contains(lbl))
    }

    pub(super) const fn unlabeled() -> Self {
        Self {
            unlabeled: true,
            overflow: false,
            labels: BTreeSet::new(),
        }
    }

    pub(super) const fn overflow() -> Self {
        Self {
            unlabeled: true,
            overflow: true,
            labels: BTreeSet::new(),
        }
    }

    pub(super) fn single_label(lbl: &'src str) -> Self {
        let mut labels = BTreeSet::new();
        labels.insert(lbl);
        Self {
            unlabeled: false,
            overflow: false,
            labels,
        }
    }
}

#[derive(Default)]
pub(super) struct JavaPatternCache<'src> {
    entries: HashMap<usize, JavaPatternBindings<'src>>,
    interned: HashMap<&'src str, Arc<str>>,
    abrupt_memo: HashMap<usize, bool>,
    escaping_breaks_memo: HashMap<usize, Arc<EscapingBreaks<'src>>>,
    escaping_continues_memo: HashMap<usize, Arc<EscapingBreaks<'src>>>,
    empty_breaks: Option<Arc<EscapingBreaks<'src>>>,
    overflow_breaks: Option<Arc<EscapingBreaks<'src>>>,
}

impl<'src> JavaPatternCache<'src> {
    pub(super) fn new() -> Self {
        Self::default()
    }

    pub(super) fn get_list(&self, expr_id: usize, when_true: bool) -> Option<JavaPatList<'src>> {
        let b = self.entries.get(&expr_id)?;
        let list = if when_true {
            &b.when_true
        } else {
            &b.when_false
        };
        (list.len() > 0).then(|| list.clone())
    }

    pub(super) fn intern(
        &mut self,
        name: &'src str,
        budget: &mut ExtractionBudget,
        target_label: &str,
    ) -> Result<Arc<str>, ClaimLockError> {
        if let Some(existing) = self.interned.get(name) {
            return Ok(Arc::clone(existing));
        }
        budget.charge_bytes(name.len(), target_label)?;
        let arc: Arc<str> = Arc::from(name);
        self.interned.insert(name, Arc::clone(&arc));
        Ok(arc)
    }

    pub(super) fn contains_key(&self, expr_id: usize) -> bool {
        self.entries.contains_key(&expr_id)
    }

    pub(super) fn insert(&mut self, expr_id: usize, bindings: JavaPatternBindings<'src>) {
        self.entries.insert(expr_id, bindings);
    }

    pub(super) fn get_lens(&self, expr_id: usize) -> (usize, usize) {
        self.entries
            .get(&expr_id)
            .map_or((0, 0), |b| (b.when_true.len(), b.when_false.len()))
    }

    pub(super) fn lookup_pair(
        &self,
        opt: Option<Node<'_>>,
    ) -> (JavaPatList<'src>, JavaPatList<'src>) {
        opt.and_then(|n| self.entries.get(&n.id()))
            .map_or_else(Default::default, |b| {
                (b.when_true.clone(), b.when_false.clone())
            })
    }

    pub(super) fn get_abrupt(&self, node_id: usize) -> Option<bool> {
        self.abrupt_memo.get(&node_id).copied()
    }

    pub(super) fn insert_abrupt(
        &mut self,
        node_id: usize,
        abrupt: bool,
        budget: &mut ExtractionBudget,
        target_label: &str,
    ) -> Result<(), ClaimLockError> {
        if let Entry::Vacant(entry) = self.abrupt_memo.entry(node_id) {
            budget.charge_bytes(size_of::<(usize, bool)>(), target_label)?;
            entry.insert(abrupt);
        }
        Ok(())
    }

    pub(super) fn get_escaping_breaks(&self, node_id: usize) -> Option<Arc<EscapingBreaks<'src>>> {
        self.escaping_breaks_memo.get(&node_id).cloned()
    }

    pub(super) fn insert_escaping_breaks(
        &mut self,
        node_id: usize,
        breaks: Arc<EscapingBreaks<'src>>,
        budget: &mut ExtractionBudget,
        target_label: &str,
    ) -> Result<(), ClaimLockError> {
        insert_escaping_entry(
            &mut self.escaping_breaks_memo,
            node_id,
            breaks,
            budget,
            target_label,
        )
    }

    pub(super) fn get_escaping_continues(
        &self,
        node_id: usize,
    ) -> Option<Arc<EscapingBreaks<'src>>> {
        self.escaping_continues_memo.get(&node_id).cloned()
    }

    pub(super) fn insert_escaping_continues(
        &mut self,
        node_id: usize,
        continues: Arc<EscapingBreaks<'src>>,
        budget: &mut ExtractionBudget,
        target_label: &str,
    ) -> Result<(), ClaimLockError> {
        insert_escaping_entry(
            &mut self.escaping_continues_memo,
            node_id,
            continues,
            budget,
            target_label,
        )
    }

    pub(super) fn empty_breaks(&mut self) -> Arc<EscapingBreaks<'src>> {
        Arc::clone(
            self.empty_breaks
                .get_or_insert_with(|| Arc::new(EscapingBreaks::default())),
        )
    }

    pub(super) fn overflow_breaks(&mut self) -> Arc<EscapingBreaks<'src>> {
        Arc::clone(
            self.overflow_breaks
                .get_or_insert_with(|| Arc::new(EscapingBreaks::overflow())),
        )
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/treesitter/java_pattern_cache.rs"]
mod tests;

fn insert_escaping_entry<'src>(
    memo: &mut HashMap<usize, Arc<EscapingBreaks<'src>>>,
    node_id: usize,
    val: Arc<EscapingBreaks<'src>>,
    budget: &mut ExtractionBudget,
    target_label: &str,
) -> Result<(), ClaimLockError> {
    if let Entry::Vacant(entry) = memo.entry(node_id) {
        let bytes = size_of::<(usize, Arc<EscapingBreaks<'src>>)>()
            .saturating_add(val.labels.len().saturating_mul(ESCAPING_LABEL_BYTES));
        budget.charge_bytes(bytes, target_label)?;
        entry.insert(val);
    }
    Ok(())
}
