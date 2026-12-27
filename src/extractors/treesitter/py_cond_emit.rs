use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use tree_sitter::Node;

use crate::errors::ClaimLockError;
use crate::extractors::languages::{CachedSymbolIndex, LanguageId, MAX_AST_DEPTH, node_text};

use super::callees::flatten_dot_chain;
use super::deps_budget::DepSink;
use super::import_lookup::{
    ImportLookup, PyCondSource, collect_python_dotted_parts, max_dot_segments_in_multi,
};
use super::local_scopes::{LocalFrameKind, LocalImportFrame};
use super::noise::is_builtin_noise_call_in_scope;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct PyCondOriginKey {
    live_id: usize,
    timeline_ptr: usize,
    stop_before: usize,
    version: usize,
}

impl PyCondOriginKey {
    const ROOT: Self = Self {
        live_id: usize::MAX,
        timeline_ptr: 0,
        stop_before: 0,
        version: 0,
    };
}

#[derive(Default)]
struct BareCallCacheEntry {
    pending_noise: Vec<String>,
    has_bare_candidates: bool,
    unresolved_checked_epoch: Option<usize>,
}

#[derive(Default)]
pub(super) struct PyCondEmitState {
    imports: HashMap<PyCondOriginKey, HashSet<String>>,
    bare_calls: HashMap<PyCondOriginKey, HashMap<String, BareCallCacheEntry>>,
    attr_calls: HashMap<PyCondOriginKey, HashMap<String, HashSet<String>>>,
    unshadow_epoch: usize,
}

impl PyCondEmitState {
    pub(super) fn bump_unshadow_epoch(&mut self) {
        self.unshadow_epoch = self.unshadow_epoch.wrapping_add(1);
    }

    const fn unshadow_epoch(&self) -> usize {
        self.unshadow_epoch
    }

    fn has_import(&self, origin: &PyCondOriginKey, key: &str) -> bool {
        self.imports
            .get(origin)
            .is_some_and(|set| set.contains(key))
    }

    fn mark_import(&mut self, origin: PyCondOriginKey, key: &str) {
        self.imports
            .entry(origin)
            .or_default()
            .insert(key.to_owned());
    }

    fn bare_call_meta(
        &self,
        origin: &PyCondOriginKey,
        key: &str,
    ) -> Option<(bool, bool, Option<usize>)> {
        self.bare_calls
            .get(origin)
            .and_then(|map| map.get(key))
            .map(|e| {
                (
                    !e.pending_noise.is_empty(),
                    e.has_bare_candidates,
                    e.unresolved_checked_epoch,
                )
            })
    }

    fn take_bare_call_pending_noise(&mut self, origin: &PyCondOriginKey, key: &str) -> Vec<String> {
        self.bare_calls
            .get_mut(origin)
            .and_then(|map| map.get_mut(key))
            .map(|e| std::mem::take(&mut e.pending_noise))
            .unwrap_or_default()
    }

    fn set_bare_call_pending_noise(
        &mut self,
        origin: &PyCondOriginKey,
        key: &str,
        pending: Vec<String>,
    ) {
        if let Some(entry) = self
            .bare_calls
            .get_mut(origin)
            .and_then(|map| map.get_mut(key))
        {
            entry.pending_noise = pending;
        }
    }

    fn set_bare_call_checked_epoch(
        &mut self,
        origin: &PyCondOriginKey,
        key: &str,
        epoch: Option<usize>,
    ) {
        if let Some(entry) = self
            .bare_calls
            .get_mut(origin)
            .and_then(|map| map.get_mut(key))
        {
            entry.unresolved_checked_epoch = epoch;
        }
    }

    fn mark_bare_call(&mut self, origin: PyCondOriginKey, key: &str, entry: BareCallCacheEntry) {
        self.bare_calls
            .entry(origin)
            .or_default()
            .insert(key.to_owned(), entry);
    }

    fn has_attr_call(&self, origin: &PyCondOriginKey, key: &str, suffix: &str) -> bool {
        self.attr_calls
            .get(origin)
            .and_then(|map| map.get(key))
            .is_some_and(|set| set.contains(suffix))
    }

    fn mark_attr_call(&mut self, origin: PyCondOriginKey, key: &str, suffix: &str) {
        self.attr_calls
            .entry(origin)
            .or_default()
            .entry(key.to_owned())
            .or_default()
            .insert(suffix.to_owned());
    }
}

impl LocalImportFrame {
    pub(super) fn class_overlay(origin_id: usize, shadowed: HashSet<String>) -> Self {
        Self {
            class_origin_id: origin_id,
            shadowed,
            kind: LocalFrameKind::ClassOverlay,
            ..Self::default()
        }
    }

    pub(super) fn with_py_cond_imports(
        mut self,
        origin_id: usize,
        cond_imports: BTreeMap<String, BTreeSet<String>>,
    ) -> Self {
        self.class_origin_id = origin_id;
        self.cond_max_dot_segments = self
            .cond_max_dot_segments
            .max(max_dot_segments_in_multi(&cond_imports));
        self.cond_imports = cond_imports;
        self
    }

    pub(super) fn bump_cond_imports_version(&mut self) {
        self.cond_imports_version = self.cond_imports_version.wrapping_add(1);
    }

    pub(super) fn cond_origin_key(&self) -> PyCondOriginKey {
        let (timeline_ptr, stop_before) = match self.class_timeline.as_ref() {
            Some((tl, stop)) => (Arc::as_ptr(tl) as usize, *stop),
            None => (0, 0),
        };
        PyCondOriginKey {
            live_id: self.class_origin_id,
            timeline_ptr,
            stop_before,
            version: self.cond_imports_version,
        }
    }

    fn is_class_cleared(&self, key: &str) -> bool {
        if self.class_cleared.is_empty() {
            return false;
        }
        if self.class_cleared.contains(key) {
            return true;
        }
        for (idx, b) in key.bytes().enumerate() {
            if b == b'.' && self.class_cleared.contains(&key[..idx]) {
                return true;
            }
        }
        false
    }

    pub(super) fn cond_imports_parts(
        &self,
        key: &str,
    ) -> (Option<&BTreeSet<String>>, &[(usize, String)]) {
        let live = self.cond_imports.get(key);
        let tl = match self.class_timeline.as_ref() {
            Some((tl, stop)) if !self.is_class_cleared(key) => tl.cond_imports_slice(key, *stop),
            _ => &[],
        };
        (live, tl)
    }
}

fn unwrap_py_callee_parens(mut callee: Node<'_>) -> Option<Node<'_>> {
    for _ in 0..MAX_AST_DEPTH {
        if callee.kind() == "parenthesized_expression" {
            let mut cur = callee.walk();
            callee = callee
                .named_children(&mut cur)
                .find(|c| c.kind() != "comment")?;
        } else {
            return Some(callee);
        }
    }
    None
}

fn format_attr_suffix<'a>(tail: &[String], method: &'a str) -> Cow<'a, str> {
    if tail.is_empty() {
        return Cow::Borrowed(method);
    }
    let cap = tail.iter().map(|s| s.len() + 1).sum::<usize>() + method.len();
    let mut out = String::with_capacity(cap);
    for seg in tail {
        out.push_str(seg);
        out.push('.');
    }
    out.push_str(method);
    Cow::Owned(out)
}

pub(super) fn emit_py_cond_call_targets(
    node: Node<'_>,
    src: &[u8],
    imports: ImportLookup<'_>,
    symbol_index: &CachedSymbolIndex,
    check_wildcards: bool,
    call_targets: &mut Vec<String>,
    sink: &mut DepSink<'_>,
) -> Result<bool, ClaimLockError> {
    if node.kind() != "call" {
        return Ok(false);
    }
    let Some(raw_callee) = node.child_by_field_name("function") else {
        return Ok(false);
    };
    let Some(callee) = unwrap_py_callee_parens(raw_callee) else {
        return Ok(false);
    };
    match callee.kind() {
        "identifier" => {
            let name = node_text(callee, src).trim();
            if name.is_empty() {
                return Ok(false);
            }
            emit_py_cond_bare_call(name, imports, symbol_index, check_wildcards, sink)
        }
        "attribute" => {
            emit_py_cond_attr_call(callee, src, imports, call_targets, sink)?;
            Ok(false)
        }
        _ => Ok(false),
    }
}

fn is_unresolved_bare_cond_target(
    canon: &str,
    imports: ImportLookup<'_>,
    symbol_index: &CachedSymbolIndex,
) -> bool {
    !canon.contains('.')
        && !is_builtin_noise_call_in_scope(LanguageId::Python, canon, false)
        && !symbol_index.contains_key(canon)
        && imports.resolve_ident(canon).is_none()
        && !imports.is_shadowed(canon)
}

#[derive(Clone, Copy)]
struct CondImportsParts<'a> {
    live: Option<&'a BTreeSet<String>>,
    tl: &'a [(usize, String)],
    count: usize,
}

fn flush_cached_bare_call(
    origin: &PyCondOriginKey,
    name: &str,
    parts: CondImportsParts<'_>,
    imports: ImportLookup<'_>,
    symbol_index: &CachedSymbolIndex,
    check_unresolved: bool,
    sink: &mut DepSink<'_>,
) -> Result<bool, ClaimLockError> {
    let Some((has_pending_noise, has_bare_candidates, checked_epoch)) =
        sink.py_cond_mut().bare_call_meta(origin, name)
    else {
        return Ok(false);
    };
    if has_pending_noise {
        let pending = sink
            .py_cond_mut()
            .take_bare_call_pending_noise(origin, name);
        sink.charge_visits(pending.len())?;
        let mut remaining = Vec::new();
        for canon in pending {
            if imports.is_shadowed(&canon) {
                sink.insert(format!("call:{canon}"))?;
            } else {
                remaining.push(canon);
            }
        }
        sink.py_cond_mut()
            .set_bare_call_pending_noise(origin, name, remaining);
    }
    let epoch = sink.py_cond_mut().unshadow_epoch();
    if !check_unresolved || !has_bare_candidates || checked_epoch == Some(epoch) {
        return Ok(false);
    }
    sink.charge_visits(parts.count)?;
    let unresolved = parts
        .live
        .into_iter()
        .flatten()
        .map(String::as_str)
        .chain(parts.tl.iter().map(|(_, c)| c.as_str()))
        .any(|canon| is_unresolved_bare_cond_target(canon, imports, symbol_index));
    let next_epoch = (!unresolved).then_some(epoch);
    sink.py_cond_mut()
        .set_bare_call_checked_epoch(origin, name, next_epoch);
    Ok(unresolved)
}

impl<'a> PyCondSource<'a> {
    fn origin_and_parts(self, key: &str) -> (PyCondOriginKey, CondImportsParts<'a>) {
        let (origin, live, tl) = match self {
            Self::Frame(frame) => {
                let (live, tl) = frame.cond_imports_parts(key);
                (frame.cond_origin_key(), live, tl)
            }
            Self::Root(multi) => (PyCondOriginKey::ROOT, multi.get(key), &[][..]),
        };
        let count = live.map_or(0, BTreeSet::len).saturating_add(tl.len());
        (origin, CondImportsParts { live, tl, count })
    }
}

fn emit_py_cond_bare_call(
    name: &str,
    imports: ImportLookup<'_>,
    symbol_index: &CachedSymbolIndex,
    check_wildcards: bool,
    sink: &mut DepSink<'_>,
) -> Result<bool, ClaimLockError> {
    let mut saw_unresolved = false;
    imports.visit_py_cond_sources(name, |source| {
        let (origin, parts) = source.origin_and_parts(name);
        if parts.count == 0 {
            return Ok(());
        }
        if sink.py_cond_mut().bare_call_meta(&origin, name).is_some() {
            saw_unresolved |= flush_cached_bare_call(
                &origin,
                name,
                parts,
                imports,
                symbol_index,
                check_wildcards && !saw_unresolved,
                sink,
            )?;
            return Ok(());
        }
        sink.charge_visits(parts.count)?;
        let mut pending_noise: Vec<String> = Vec::new();
        let mut has_bare_candidates = false;
        let mut frame_unresolved = false;
        let iter = parts
            .live
            .into_iter()
            .flatten()
            .map(String::as_str)
            .chain(parts.tl.iter().map(|(_, c)| c.as_str()));
        for canon in iter {
            if canon.contains('.') {
                if !is_builtin_noise_call_in_scope(LanguageId::Python, canon, false) {
                    sink.insert(format!("call:{canon}"))?;
                }
            } else if is_builtin_noise_call_in_scope(LanguageId::Python, canon, false) {
                if symbol_index.contains_key(canon) || imports.is_shadowed(canon) {
                    sink.insert(format!("call:{canon}"))?;
                } else if !pending_noise.iter().any(|p| p == canon) {
                    pending_noise.push(canon.to_owned());
                }
            } else {
                sink.insert(format!("call:{canon}"))?;
                if !symbol_index.contains_key(canon) {
                    has_bare_candidates = true;
                    if check_wildcards
                        && !frame_unresolved
                        && imports.resolve_ident(canon).is_none()
                        && !imports.is_shadowed(canon)
                    {
                        frame_unresolved = true;
                    }
                }
            }
        }
        let epoch = sink.py_cond_mut().unshadow_epoch();
        let entry = BareCallCacheEntry {
            pending_noise,
            has_bare_candidates,
            unresolved_checked_epoch: (check_wildcards && !frame_unresolved).then_some(epoch),
        };
        sink.py_cond_mut().mark_bare_call(origin, name, entry);
        saw_unresolved |= frame_unresolved;
        Ok(())
    })?;
    Ok(saw_unresolved)
}

fn emit_py_cond_attr_call(
    callee: Node<'_>,
    src: &[u8],
    imports: ImportLookup<'_>,
    call_targets: &mut Vec<String>,
    sink: &mut DepSink<'_>,
) -> Result<(), ClaimLockError> {
    let (Some(obj), Some(attr)) = (
        callee.child_by_field_name("object"),
        callee.child_by_field_name("attribute"),
    ) else {
        return Ok(());
    };
    let method = node_text(attr, src).trim();
    if method.is_empty() {
        return Ok(());
    }
    let Some(chain) = flatten_dot_chain(obj, src) else {
        return Ok(());
    };
    let max_segs = imports.max_dot_segments().max(1);
    let mut buf = String::new();
    let mut emitted_any = false;
    for (idx, seg) in chain.iter().enumerate() {
        if idx >= max_segs {
            break;
        }
        if idx > 0 {
            buf.push('.');
        }
        buf.push_str(seg);
        let suffix = format_attr_suffix(&chain[idx + 1..], method);
        imports.visit_py_cond_sources(buf.as_str(), |source| {
            let (origin, parts) = source.origin_and_parts(buf.as_str());
            if parts.count == 0 {
                return Ok(());
            }
            emitted_any = true;
            if sink
                .py_cond_mut()
                .has_attr_call(&origin, buf.as_str(), suffix.as_ref())
            {
                return Ok(());
            }
            sink.charge_visits(parts.count)?;
            sink.py_cond_mut()
                .mark_attr_call(origin, buf.as_str(), suffix.as_ref());
            let iter = parts
                .live
                .into_iter()
                .flatten()
                .map(String::as_str)
                .chain(parts.tl.iter().map(|(_, c)| c.as_str()));
            for canon in iter {
                sink.insert(format!("call:{canon}.{suffix}"))?;
            }
            Ok(())
        })?;
    }
    if emitted_any && call_targets.len() == 1 && call_targets[0].starts_with("*.") {
        call_targets.clear();
    }
    Ok(())
}

pub(super) fn emit_py_cond_import_refs(
    node: Node<'_>,
    ancestors: Option<&[Node<'_>]>,
    src: &[u8],
    imports: ImportLookup<'_>,
    sink: &mut DepSink<'_>,
) -> Result<(), ClaimLockError> {
    let root_name = node_text(node, src).trim();
    if root_name.is_empty() {
        return Ok(());
    }
    let max_segs = imports.max_dot_segments().max(1);
    let parts = collect_python_dotted_parts(node, ancestors, root_name, src, max_segs);
    let mut buf = String::new();
    for (idx, seg) in parts.iter().enumerate() {
        if idx >= max_segs {
            break;
        }
        if idx > 0 {
            buf.push('.');
        }
        buf.push_str(seg);
        imports.visit_py_cond_sources(buf.as_str(), |source| {
            let (origin, parts) = source.origin_and_parts(buf.as_str());
            if parts.count == 0 {
                return Ok(());
            }
            if sink.py_cond_mut().has_import(&origin, buf.as_str()) {
                return Ok(());
            }
            sink.charge_visits(parts.count)?;
            sink.py_cond_mut().mark_import(origin, buf.as_str());
            let iter = parts
                .live
                .into_iter()
                .flatten()
                .map(String::as_str)
                .chain(parts.tl.iter().map(|(_, c)| c.as_str()));
            for canon in iter {
                sink.insert(format!("import:{canon}"))?;
            }
            Ok(())
        })?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/treesitter/py_cond_emit.rs"]
mod tests;
