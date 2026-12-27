use std::collections::{BTreeSet, HashMap, HashSet};

use tree_sitter::Node;

use crate::errors::ClaimLockError;
use crate::extractors::languages::MAX_AST_DEPTH;

use super::java_enclosing::JavaEnclosingScope;
use super::java_enclosing::JavaScopeMark;
use super::local_scopes::LocalImportFrame;
use super::local_scopes_js_multi::{JsMultiEmitCache, JsMultiOrigin};
use super::py_cond_emit::PyCondEmitState;
use super::rust_local_shadows::{RustLocalShadows, RustShadowMark};
use super::rust_scopes::RustModScopes;
use super::{ExtractionBudget, ParsedSource, is_js_ts_language};
use crate::extractors::languages::LanguageId;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum EnclosingDepsScopeKey {
    Root,
    Rust {
        parent_id: usize,
        macro_count: usize,
    },
    Java {
        parent_id: usize,
    },
    LocalHoisted {
        parent_id: usize,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct SubtreeDepsKey {
    pub(super) node_id: usize,
    pub(super) scope_key: EnclosingDepsScopeKey,
}

pub(super) fn ast_depth_error(target_label: &str) -> ClaimLockError {
    ClaimLockError::broken_target(
        target_label,
        format!("AST nesting depth exceeds limit of {MAX_AST_DEPTH}"),
    )
}

pub(super) enum DepWalkEvent<'tree> {
    Enter(Node<'tree>, usize),
    EnterJavaCallName(Node<'tree>, usize),
    PushAncestor(Node<'tree>),
    PopAncestor,
    PopRustMod,
    PopRustShadow(RustShadowMark),
    ApplyRustValueShadow(Vec<String>, usize),
    ApplyRustMacroShadow(String, usize),
    PopLocalScope,
    PushLocalFrame(Box<LocalImportFrame>),
    ApplyLocalShadow(Vec<String>),
    ApplyPythonClassShadow(Vec<String>),
    ApplyPythonClassDel(Vec<String>),
    ClearPythonClassOverlays(Vec<String>),
    SetPythonClassCond(usize),
    PopJavaScope(JavaScopeMark),
    BindJavaPattern(usize, bool),
    BindJavaLocalRange(usize, usize),
}

pub(super) struct DepScopes<'a, 'src> {
    pub(super) rust: Option<&'a mut RustModScopes<'src>>,
    pub(super) rust_shadows: Option<&'a mut RustLocalShadows>,
    pub(super) local: &'a mut Vec<LocalImportFrame>,
    pub(super) java: Option<&'a mut JavaEnclosingScope>,
}

impl DepScopes<'_, '_> {
    /// Runs `f` with outer-item `RustLocalShadows` and scope cache key when `prefix` belongs to
    /// an enclosing `impl<...>`/`trait<...>` outside `sym_parent_id`.
    pub(super) fn with_prefix_scope<R>(
        &mut self,
        parsed: &ParsedSource,
        prefix: Node<'_>,
        sym_parent_id: Option<usize>,
        target_label: &str,
        default_key: Option<EnclosingDepsScopeKey>,
        f: impl FnOnce(&mut DepScopes<'_, '_>, Option<EnclosingDepsScopeKey>) -> R,
    ) -> Result<R, ClaimLockError> {
        let lang_id = parsed.lang_id();
        let mut psh = if lang_id == LanguageId::Rust
            && let Some(rs_depth) = self.rust.as_deref().map(RustModScopes::depth)
        {
            RustLocalShadows::build_for_outer_prefix(
                parsed,
                prefix,
                sym_parent_id,
                rs_depth,
                target_label,
            )?
        } else {
            None
        };
        if let Some(ref mut outer) = psh {
            let mut ps = DepScopes {
                rust: self.rust.as_deref_mut(),
                rust_shadows: Some(outer),
                local: self.local,
                java: self.java.as_deref_mut(),
            };
            let pk = compute_enclosing_deps_scope_key(lang_id, prefix, &ps);
            Ok(f(&mut ps, pk))
        } else {
            Ok(f(self, default_key))
        }
    }
}

pub(super) fn compute_enclosing_deps_scope_key(
    lang_id: LanguageId,
    sym_node: Node<'_>,
    scopes: &DepScopes<'_, '_>,
) -> Option<EnclosingDepsScopeKey> {
    if scopes.rust.as_deref().is_none_or(RustModScopes::is_at_root)
        && scopes
            .rust_shadows
            .as_deref()
            .is_none_or(RustLocalShadows::is_empty)
        && scopes.local.is_empty()
        && scopes
            .java
            .as_deref()
            .is_none_or(JavaEnclosingScope::is_empty)
    {
        return Some(EnclosingDepsScopeKey::Root);
    }
    let parent_id = sym_node.parent()?.id();
    if lang_id == LanguageId::Rust {
        let macro_count = scopes
            .rust_shadows
            .as_deref()
            .map_or(0, RustLocalShadows::base_macro_count);
        return Some(EnclosingDepsScopeKey::Rust {
            parent_id,
            macro_count,
        });
    }
    if lang_id == LanguageId::Java
        && scopes
            .java
            .as_deref()
            .is_some_and(JavaEnclosingScope::has_only_type_scopes)
    {
        return Some(EnclosingDepsScopeKey::Java { parent_id });
    }
    is_js_ts_language(lang_id).then_some(EnclosingDepsScopeKey::LocalHoisted { parent_id })
}

pub(super) struct DepAncestorState<'tree> {
    active: bool,
    stack: Vec<Node<'tree>>,
}

impl<'tree> DepAncestorState<'tree> {
    pub(super) fn new(roots: &[Node<'tree>]) -> Self {
        let active = roots.len() == 1;
        let mut stack = Vec::new();
        if active && let Some(first) = roots.first() {
            let mut cur = first.parent();
            let mut steps = 0usize;
            while let Some(p) = cur
                && steps < MAX_AST_DEPTH
            {
                stack.push(p);
                cur = p.parent();
                steps += 1;
            }
            stack.reverse();
        }
        Self { active, stack }
    }

    pub(super) fn parent(&self) -> Option<Node<'tree>> {
        self.active.then(|| self.stack.last().copied()).flatten()
    }

    pub(super) fn slice(&self) -> Option<&[Node<'tree>]> {
        self.active.then_some(self.stack.as_slice())
    }

    pub(super) fn push(&mut self, node: Node<'tree>) {
        if self.active {
            self.stack.push(node);
        }
    }

    pub(super) fn pop(&mut self) {
        if self.active {
            self.stack.pop();
        }
    }

    pub(super) fn enter_speculative(&self, walk_stack: &mut Vec<DepWalkEvent<'tree>>) -> usize {
        let before = walk_stack.len();
        if self.active {
            walk_stack.push(DepWalkEvent::PopAncestor);
        }
        before
    }

    pub(super) fn finish_speculative(
        &mut self,
        node: Node<'tree>,
        entered: bool,
        before: usize,
        walk_stack: &mut Vec<DepWalkEvent<'tree>>,
    ) -> bool {
        if self.active {
            if !entered || walk_stack.len() == before + 1 {
                walk_stack.pop();
            } else {
                self.stack.push(node);
            }
        }
        entered
    }

    pub(super) fn push_children_scope(
        &mut self,
        node: Node<'tree>,
        walk_stack: &mut Vec<DepWalkEvent<'tree>>,
    ) {
        if self.active && node.child_count() > 0 {
            self.stack.push(node);
            walk_stack.push(DepWalkEvent::PopAncestor);
        }
    }

    pub(super) fn apply_event(&mut self, event: &DepWalkEvent<'tree>) {
        match *event {
            DepWalkEvent::PushAncestor(n) => self.push(n),
            DepWalkEvent::PopAncestor => self.pop(),
            _ => {}
        }
    }
}

pub(super) fn pop_parent<'a, 'b>(
    node: Node<'a>,
    ancestors: Option<&'b [Node<'a>]>,
) -> (Option<Node<'a>>, Option<&'b [Node<'a>]>) {
    match ancestors {
        Some(chain) => match chain.split_last() {
            Some((&p, rest)) => (Some(p), Some(rest)),
            None => (None, Some(&[])),
        },
        None => (node.parent(), None),
    }
}

pub(super) fn has_active_wildcards(
    file_wildcards: &[String],
    file_wildcards_emitted: bool,
    scopes: &DepScopes<'_, '_>,
) -> bool {
    (!file_wildcards.is_empty() && !file_wildcards_emitted)
        || super::local_scopes::has_active_local_wildcards(scopes.local)
        || scopes
            .rust
            .as_deref()
            .is_some_and(RustModScopes::has_active_external_globs)
}

pub(super) fn emit_active_wildcards(
    scopes: &mut DepScopes<'_, '_>,
    file_wildcards: &[String],
    file_wildcards_emitted: &mut bool,
    sink: &mut DepSink<'_>,
) -> Result<(), ClaimLockError> {
    if let Some(rs) = scopes.rust.as_deref() {
        rs.emit_active_external_globs(sink)?;
    } else {
        if !*file_wildcards_emitted {
            for w in file_wildcards {
                sink.insert(format!("import:{w}"))?;
            }
            *file_wildcards_emitted = true;
        }
        super::local_scopes::emit_active_local_wildcards(scopes.local, sink)?;
    }
    Ok(())
}

pub(super) struct DepAccum<'a> {
    pub(super) parsed: &'a ParsedSource,
    pub(super) target_label: &'a str,
    pub(super) budget: &'a mut ExtractionBudget,
    pub(super) deps: &'a mut BTreeSet<String>,
    js_multi_cache: JsMultiEmitCache,
    pub(super) py_cond: PyCondEmitState,
    charged_py_class_timelines: HashSet<usize>,
    ts_using_seq_cache: HashMap<usize, bool>,
}

impl<'a> DepAccum<'a> {
    pub(super) fn new(
        parsed: &'a ParsedSource,
        target_label: &'a str,
        budget: &'a mut ExtractionBudget,
        deps: &'a mut BTreeSet<String>,
    ) -> Self {
        Self {
            parsed,
            target_label,
            budget,
            deps,
            js_multi_cache: JsMultiEmitCache::default(),
            py_cond: PyCondEmitState::default(),
            charged_py_class_timelines: HashSet::new(),
            ts_using_seq_cache: HashMap::new(),
        }
    }

    pub(super) fn mark_py_class_timeline_charged(&mut self, body_id: usize) -> bool {
        self.charged_py_class_timelines.insert(body_id)
    }

    pub(super) fn insert_dep(&mut self, dep: String) -> Result<(), ClaimLockError> {
        self.sink().insert(dep)
    }

    pub(super) fn sink(&mut self) -> DepSink<'_> {
        DepSink {
            deps: self.deps,
            budget: self.budget,
            target_label: self.target_label,
            js_multi: &mut self.js_multi_cache,
            py_cond: &mut self.py_cond,
            ts_using_seq_cache: &mut self.ts_using_seq_cache,
        }
    }
}

/// Budget-checked sink for `(deps)` strings, charging `ExtractionBudget::charge_bytes`
/// before inserting each distinct dependency entry so memory amplification fails closed.
pub(super) struct DepSink<'a> {
    deps: &'a mut BTreeSet<String>,
    budget: &'a mut ExtractionBudget,
    target_label: &'a str,
    js_multi: &'a mut JsMultiEmitCache,
    py_cond: &'a mut PyCondEmitState,
    ts_using_seq_cache: &'a mut HashMap<usize, bool>,
}

impl DepSink<'_> {
    pub(super) fn ts_using_seq_cache_mut(&mut self) -> &mut HashMap<usize, bool> {
        self.ts_using_seq_cache
    }
    pub(super) fn py_cond_mut(&mut self) -> &mut PyCondEmitState {
        self.py_cond
    }

    pub(super) fn charge_visits(&mut self, visits: usize) -> Result<(), ClaimLockError> {
        self.budget.charge_visits(visits, self.target_label)
    }

    pub(super) fn mark_js_multi_ident(&mut self, origin: JsMultiOrigin, key: &str) -> bool {
        self.js_multi.mark_ident(origin, key)
    }

    pub(super) fn mark_js_multi_call(
        &mut self,
        origin: JsMultiOrigin,
        key: &str,
        suffix: Option<&str>,
    ) -> bool {
        self.js_multi.mark_call(origin, key, suffix)
    }

    pub(super) fn ast_depth_error(&self) -> ClaimLockError {
        ast_depth_error(self.target_label)
    }

    pub(super) fn insert(&mut self, dep: String) -> Result<(), ClaimLockError> {
        if !self.deps.contains(&dep) {
            self.budget
                .charge_bytes(dep.len().saturating_add(1), self.target_label)?;
            self.deps.insert(dep);
        }
        Ok(())
    }

    pub(super) fn extend_from_temp(&mut self, tmp: BTreeSet<String>) -> Result<(), ClaimLockError> {
        for dep in tmp {
            self.insert(dep)?;
        }
        Ok(())
    }

    pub(super) fn capture<R>(
        &mut self,
        f: impl FnOnce(&mut BTreeSet<String>) -> R,
    ) -> Result<R, ClaimLockError> {
        let mut tmp = BTreeSet::new();
        let out = f(&mut tmp);
        self.extend_from_temp(tmp)?;
        Ok(out)
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/treesitter/deps_budget.rs"]
mod tests;
