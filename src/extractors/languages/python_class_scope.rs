use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use tree_sitter::Node;

use super::python_bindings::{
    collect_python_ident_children, collect_python_stmt_bindings_at, extract_python_type_alias_name,
};
use super::python_class_headers::{
    apply_python_control_header_timeline_events, apply_python_decorated_def_timeline,
    apply_python_def_header_walrus_events, apply_python_delete_timeline,
    collect_python_header_walrus_events,
};
use super::python_imports::{
    extract_import_from_stmt, extract_import_stmt, is_python_control_flow,
};
#[cfg(test)]
use super::python_scope::PythonScopeBindings;
use super::{
    ImportBudget, MAX_AST_DEPTH, MAX_SYMBOL_NESTING_DEPTH, node_text,
    remove_import_and_dotted_children,
};

#[derive(Debug, Clone)]
pub(crate) enum PyClassNameAction {
    Import(String),
    Shadow,
    Del,
    Global,
    Nonlocal,
}

#[derive(Debug, Clone)]
pub(crate) struct PyClassNameEvent {
    pub(crate) effective_byte: usize,
    pub(crate) action: PyClassNameAction,
}

#[derive(Debug, Default)]
pub(crate) struct PyClassTimeline {
    pub(crate) events: HashMap<String, Vec<PyClassNameEvent>>,
    pub(crate) cond_clear_bytes: HashMap<String, Vec<usize>>,
    pub(crate) cond_imports: HashMap<String, Vec<(usize, String)>>,
    pub(crate) import_alls: Vec<(usize, String)>,
    pub(crate) unique_wildcards: Vec<(usize, String)>,
    pub(crate) event_bytes: Vec<usize>,
    pub(crate) max_dot_segments: usize,
    pub(crate) first_depth_exceeded_byte: Option<usize>,
    pub(crate) first_exhausted_byte: Option<usize>,
}

impl PyClassTimeline {
    pub(crate) fn lookup(&self, key: &str, stop_before_byte: usize) -> Option<&PyClassNameAction> {
        let events = self.events.get(key)?;
        let idx = events.partition_point(|e| e.effective_byte <= stop_before_byte);
        idx.checked_sub(1).map(|i| &events[i].action)
    }

    pub(crate) fn cond_imports_slice(
        &self,
        key: &str,
        stop_before_byte: usize,
    ) -> &[(usize, String)] {
        let Some(conds) = self.cond_imports.get(key) else {
            return &[];
        };
        let min_byte = self.cond_clear_bytes.get(key).map_or(0, |clears| {
            let idx = clears.partition_point(|&b| b <= stop_before_byte);
            idx.checked_sub(1).map_or(0, |i| clears[i])
        });
        let start = conds.partition_point(|(b, _)| *b <= min_byte);
        let end = conds.partition_point(|(b, _)| *b <= stop_before_byte);
        &conds[start..end]
    }

    pub(crate) fn has_errors_before(&self, stop_before_byte: usize) -> (bool, bool) {
        (
            self.first_depth_exceeded_byte
                .is_some_and(|b| b < stop_before_byte),
            self.first_exhausted_byte
                .is_some_and(|b| b < stop_before_byte),
        )
    }

    pub(crate) fn prior_charge_units(&self, stop_before_byte: usize) -> usize {
        let ev = self.event_bytes.partition_point(|&b| b <= stop_before_byte);
        let imps = self
            .import_alls
            .partition_point(|(b, _)| *b <= stop_before_byte);
        ev.saturating_add(imps).max(1)
    }

    pub(crate) fn unique_wildcard_count_before(&self, stop_before_byte: usize) -> usize {
        self.unique_wildcards
            .partition_point(|(b, _)| *b <= stop_before_byte)
    }

    #[cfg(test)]
    pub(crate) fn wildcards_before(&self, stop_before_byte: usize) -> &[(usize, String)] {
        &self.unique_wildcards[..self.unique_wildcard_count_before(stop_before_byte)]
    }

    #[cfg(test)]
    pub(crate) fn materialize_before(&self, stop_before_byte: usize) -> PythonScopeBindings {
        let (depth_exceeded, exhausted) = self.has_errors_before(stop_before_byte);
        let mut out = PythonScopeBindings {
            depth_exceeded,
            exhausted,
            ..PythonScopeBindings::default()
        };
        for (name, evs) in &self.events {
            let idx = evs.partition_point(|e| e.effective_byte <= stop_before_byte);
            let Some(last_idx) = idx.checked_sub(1) else {
                continue;
            };
            match &evs[last_idx].action {
                PyClassNameAction::Import(v) => {
                    out.map.insert(name.clone(), v.clone());
                }
                PyClassNameAction::Shadow => {
                    out.shadowed.insert(name.clone());
                }
                PyClassNameAction::Global => {
                    out.globals.insert(name.clone());
                }
                PyClassNameAction::Del | PyClassNameAction::Nonlocal => {}
            }
        }
        let imp_end = self
            .import_alls
            .partition_point(|(b, _)| *b <= stop_before_byte);
        for (_, imp) in &self.import_alls[..imp_end] {
            out.all.insert(imp.clone());
        }
        out
    }
}

pub(super) fn collect_py_class_globals<'a>(
    body: Node<'_>,
    src: &'a [u8],
    out: &mut HashSet<&'a str>,
) {
    let mut stack = vec![(body, 0usize)];
    while let Some((node, d)) = stack.pop() {
        if d >= MAX_AST_DEPTH {
            continue;
        }
        match node.kind() {
            "function_definition" | "class_definition" | "lambda" => {}
            "global_statement" => {
                let mut cur = node.walk();
                for c in node.named_children(&mut cur) {
                    if c.kind() == "identifier" {
                        let name = node_text(c, src).trim();
                        if !name.is_empty() {
                            out.insert(name);
                        }
                    }
                }
            }
            _ => {
                let mut cur = node.walk();
                for c in node.named_children(&mut cur) {
                    if c.child_count() > 0 {
                        stack.push((c, d + 1));
                    }
                }
            }
        }
    }
}

fn unwrap_py_parens<'tree>(mut node: Node<'tree>, depth: &mut usize) -> Option<Node<'tree>> {
    while node.kind() == "parenthesized_expression" {
        if *depth > MAX_AST_DEPTH {
            return None;
        }
        *depth += 1;
        let mut cur = node.walk();
        node = node
            .named_children(&mut cur)
            .find(|c| c.kind() != "comment")?;
    }
    Some(node)
}

pub(super) fn extract_py_attr_path<'a>(mut node: Node<'_>, src: &'a [u8]) -> Option<Vec<&'a str>> {
    let mut rev = Vec::new();
    let mut attr_depth = 0usize;
    let mut paren_depth = 0usize;
    loop {
        node = unwrap_py_parens(node, &mut paren_depth)?;
        if node.kind() != "attribute" {
            break;
        }
        if attr_depth > MAX_SYMBOL_NESTING_DEPTH {
            return None;
        }
        let attr = node.child_by_field_name("attribute")?;
        let attr_text = node_text(attr, src).trim();
        if attr_text.is_empty() {
            return None;
        }
        rev.push(attr_text);
        node = node.child_by_field_name("object")?;
        attr_depth += 1;
    }
    if node.kind() != "identifier" || rev.is_empty() {
        return None;
    }
    let root = node_text(node, src).trim();
    if root.is_empty() {
        return None;
    }
    rev.push(root);
    rev.reverse();
    Some(rev)
}

pub(super) struct TimelineBuilder {
    timeline: PyClassTimeline,
    active_dotted: HashMap<String, HashSet<String>>,
    cond_dotted: HashMap<String, HashSet<String>>,
    cur_globals: HashSet<String>,
    cur_nonlocals: HashSet<String>,
    in_conditional: usize,
    budget: ImportBudget,
}

impl TimelineBuilder {
    fn new() -> Self {
        Self {
            timeline: PyClassTimeline::default(),
            active_dotted: HashMap::new(),
            cond_dotted: HashMap::new(),
            cur_globals: HashSet::new(),
            cur_nonlocals: HashSet::new(),
            in_conditional: 0,
            budget: ImportBudget::default(),
        }
    }

    pub(super) fn mark_depth_exceeded(&mut self, byte: usize) {
        self.timeline.first_depth_exceeded_byte = Some(
            self.timeline
                .first_depth_exceeded_byte
                .map_or(byte, |prev| prev.min(byte)),
        );
    }

    fn record_event(
        &mut self,
        name: &str,
        effective_byte: usize,
        action: PyClassNameAction,
        clears_cond: bool,
    ) {
        self.timeline.event_bytes.push(effective_byte);
        self.timeline
            .events
            .entry(name.to_owned())
            .or_default()
            .push(PyClassNameEvent {
                effective_byte,
                action,
            });
        if clears_cond {
            self.timeline
                .cond_clear_bytes
                .entry(name.to_owned())
                .or_default()
                .push(effective_byte);
        }
    }

    fn clear_dotted(&mut self, name: &str, effective_byte: usize) {
        let active = self.active_dotted.remove(name);
        if let Some(children) = active.as_ref() {
            for child in children {
                self.record_event(child, effective_byte, PyClassNameAction::Del, true);
            }
        }
        if let Some(children) = self.cond_dotted.remove(name) {
            for child in children {
                if !active.as_ref().is_some_and(|a| a.contains(&child)) {
                    self.record_event(&child, effective_byte, PyClassNameAction::Del, true);
                }
            }
        }
    }

    pub(super) fn apply_shadow(&mut self, raw: &str, effective_byte: usize) {
        let name = raw.trim();
        if self.in_conditional > 0
            || name.is_empty()
            || self.cur_globals.contains(name)
            || self.cur_nonlocals.contains(name)
        {
            return;
        }
        self.clear_dotted(name, effective_byte);
        self.record_event(name, effective_byte, PyClassNameAction::Shadow, true);
    }

    fn demote_or_unshadow_key(&mut self, key: &str, effective_byte: usize, preserve_scope: bool) {
        let last = self
            .timeline
            .events
            .get(key)
            .and_then(|evs| evs.last())
            .map(|e| &e.action);
        match last {
            Some(PyClassNameAction::Import(canon)) => {
                let canon = canon.clone();
                self.timeline.event_bytes.push(effective_byte);
                self.timeline
                    .cond_imports
                    .entry(key.to_owned())
                    .or_default()
                    .push((effective_byte, canon));
                let action = if preserve_scope && self.cur_globals.contains(key) {
                    PyClassNameAction::Global
                } else if preserve_scope && self.cur_nonlocals.contains(key) {
                    PyClassNameAction::Nonlocal
                } else {
                    PyClassNameAction::Del
                };
                self.record_event(key, effective_byte, action, false);
            }
            Some(PyClassNameAction::Shadow)
                if !preserve_scope
                    || (!self.cur_globals.contains(key) && !self.cur_nonlocals.contains(key)) =>
            {
                self.record_event(key, effective_byte, PyClassNameAction::Del, false);
            }
            _ => {}
        }
    }

    pub(super) fn apply_cond_del(&mut self, raw: &str, effective_byte: usize) {
        let name = raw.trim();
        if name.is_empty() {
            return;
        }
        self.demote_or_unshadow_key(name, effective_byte, true);
        // Move demoted dotted children out of `active_dotted` into `cond_dotted` so repeated
        // conditional `del` stays O(1) while a later unconditional `clear_dotted` still clears them.
        if let Some(children) = self.active_dotted.remove(name) {
            for child in &children {
                self.demote_or_unshadow_key(child, effective_byte, false);
            }
            self.cond_dotted
                .entry(name.to_owned())
                .or_default()
                .extend(children);
        }
    }

    pub(super) fn apply_del(&mut self, raw: &str, effective_byte: usize) {
        let name = raw.trim();
        if name.is_empty() {
            return;
        }
        if self.in_conditional > 0 {
            self.apply_cond_del(name, effective_byte);
            return;
        }
        self.clear_dotted(name, effective_byte);
        let action = if self.cur_globals.contains(name) {
            PyClassNameAction::Global
        } else if self.cur_nonlocals.contains(name) {
            PyClassNameAction::Nonlocal
        } else {
            PyClassNameAction::Del
        };
        self.record_event(name, effective_byte, action, true);
    }

    fn apply_global(&mut self, raw: &str, effective_byte: usize) {
        let name = raw.trim();
        if !name.is_empty() {
            self.clear_dotted(name, effective_byte);
            self.cur_nonlocals.remove(name);
            self.cur_globals.insert(name.to_owned());
            self.record_event(name, effective_byte, PyClassNameAction::Global, true);
        }
    }

    fn apply_nonlocal(&mut self, raw: &str, effective_byte: usize) {
        let name = raw.trim();
        if !name.is_empty() {
            self.clear_dotted(name, effective_byte);
            self.cur_globals.remove(name);
            self.cur_nonlocals.insert(name.to_owned());
            self.record_event(name, effective_byte, PyClassNameAction::Nonlocal, true);
        }
    }

    fn apply_import_node(&mut self, node: Node<'_>, src: &[u8], is_from: bool) {
        let (mut tmp_map, mut tmp_all) = (BTreeMap::new(), BTreeSet::new());
        if is_from {
            extract_import_from_stmt(node, src, &mut tmp_map, &mut tmp_all, &mut self.budget);
        } else {
            extract_import_stmt(node, src, &mut tmp_map, &mut tmp_all, &mut self.budget);
        }
        if self.budget.is_exhausted() {
            let start = node.start_byte();
            self.timeline.first_exhausted_byte = Some(
                self.timeline
                    .first_exhausted_byte
                    .map_or(start, |prev| prev.min(start)),
            );
            return;
        }
        let effective_byte = node.end_byte();
        for imp in tmp_all {
            self.timeline.import_alls.push((effective_byte, imp));
        }
        let is_cond = self.in_conditional > 0;
        for (k, v) in tmp_map {
            let segs = k.bytes().filter(|&b| b == b'.').count() + 1;
            self.timeline.max_dot_segments = self.timeline.max_dot_segments.max(segs);
            if !is_cond && !k.contains('.') && v != k {
                self.clear_dotted(&k, effective_byte);
            } else if let Some((root, _)) = k.split_once('.') {
                let target = if is_cond {
                    &mut self.cond_dotted
                } else {
                    &mut self.active_dotted
                };
                target.entry(root.to_owned()).or_default().insert(k.clone());
            }
            if is_cond {
                self.timeline.event_bytes.push(effective_byte);
                self.timeline
                    .cond_imports
                    .entry(k)
                    .or_default()
                    .push((effective_byte, v));
            } else {
                self.record_event(&k, effective_byte, PyClassNameAction::Import(v), true);
            }
        }
    }

    fn finish(mut self) -> PyClassTimeline {
        for evs in self.timeline.events.values_mut() {
            if !evs.is_sorted_by_key(|e| e.effective_byte) {
                evs.sort_by_key(|e| e.effective_byte);
            }
        }
        for clears in self.timeline.cond_clear_bytes.values_mut() {
            if !clears.is_sorted() {
                clears.sort_unstable();
            }
        }
        for conds in self.timeline.cond_imports.values_mut() {
            if !conds.is_sorted_by_key(|(b, _)| *b) {
                conds.sort_by_key(|(b, _)| *b);
            }
        }
        if !self.timeline.event_bytes.is_sorted() {
            self.timeline.event_bytes.sort_unstable();
        }
        if !self.timeline.import_alls.is_sorted_by_key(|(b, _)| *b) {
            self.timeline.import_alls.sort_by_key(|(b, _)| *b);
        }
        let mut seen = HashSet::new();
        for (b, imp) in &self.timeline.import_alls {
            if (imp == "*" || imp.ends_with(".*")) && seen.insert(imp.as_str()) {
                self.timeline.unique_wildcards.push((*b, imp.clone()));
            }
        }
        self.timeline
    }
}

enum PyTimelineWalk<'tree> {
    Node(Node<'tree>, usize),
    SetConditional(usize),
    CondDel(Vec<String>, usize),
}

/// Builds a single linear timeline of class-body bindings (`import`, `global`, `nonlocal`, `del`,
/// assignments, `def`/`class`/`type` aliases, and header walrus expressions) in O(M).
pub(crate) fn build_python_class_timeline(class_body: Node<'_>, src: &[u8]) -> PyClassTimeline {
    let mut builder = TimelineBuilder::new();
    let mut stack = vec![PyTimelineWalk::Node(class_body, 0usize)];
    while let Some(event) = stack.pop() {
        if builder.budget.is_exhausted() {
            break;
        }
        let (node, d) = match event {
            PyTimelineWalk::SetConditional(prev) => {
                builder.in_conditional = prev;
                continue;
            }
            PyTimelineWalk::CondDel(names, eff_byte) => {
                for name in names {
                    builder.apply_cond_del(&name, eff_byte);
                }
                continue;
            }
            PyTimelineWalk::Node(node, d) => (node, d),
        };
        if d >= MAX_AST_DEPTH {
            builder.mark_depth_exceeded(node.start_byte());
            continue;
        }
        step_python_class_timeline_node(node, d, src, &mut builder, &mut stack);
    }
    builder.finish()
}

fn push_timeline_children_with_cond<'tree>(
    node: Node<'tree>,
    d: usize,
    prev_cond: usize,
    uncond_ids: &[usize],
    stack: &mut Vec<PyTimelineWalk<'tree>>,
) {
    let start = stack.len();
    let mut cur = node.walk();
    for child in node.children(&mut cur) {
        if !child.is_named() {
            continue;
        }
        if uncond_ids.contains(&child.id()) {
            stack.push(PyTimelineWalk::Node(child, d + 1));
        } else {
            stack.push(PyTimelineWalk::SetConditional(prev_cond + 1));
            stack.push(PyTimelineWalk::Node(child, d + 1));
            stack.push(PyTimelineWalk::SetConditional(prev_cond));
        }
    }
    stack[start..].reverse();
}

fn step_python_class_timeline_node<'tree>(
    node: Node<'tree>,
    d: usize,
    src: &[u8],
    builder: &mut TimelineBuilder,
    stack: &mut Vec<PyTimelineWalk<'tree>>,
) {
    match node.kind() {
        "import_statement" => builder.apply_import_node(node, src, false),
        "import_from_statement" | "future_import_statement" => {
            builder.apply_import_node(node, src, true);
        }
        "global_statement" => {
            let mut names = HashSet::new();
            collect_python_ident_children(node, src, &mut names);
            let effective_byte = node.end_byte();
            for name in names {
                builder.apply_global(&name, effective_byte);
            }
        }
        "nonlocal_statement" => {
            let mut names = HashSet::new();
            collect_python_ident_children(node, src, &mut names);
            let effective_byte = node.end_byte();
            for name in names {
                builder.apply_nonlocal(&name, effective_byte);
            }
        }
        "delete_statement" => apply_python_delete_timeline(node, src, d, builder),
        "function_definition" | "class_definition" => {
            apply_python_def_header_walrus_events(node, src, d, builder);
            if let Some(n) = node.child_by_field_name("name") {
                builder.apply_shadow(node_text(n, src), node.end_byte());
            }
        }
        "decorated_definition" => apply_python_decorated_def_timeline(node, src, d, builder),
        "type_alias_statement" => {
            if let Some(name) = extract_python_type_alias_name(node, src) {
                builder.apply_shadow(&name, node.end_byte());
            }
        }
        "expression_statement" => {
            let (mut bound, mut depth_exceeded) = (HashSet::new(), false);
            collect_python_stmt_bindings_at(node, src, d, &mut bound, &mut depth_exceeded);
            let effective_byte = node.end_byte();
            for name in bound {
                builder.apply_shadow(&name, effective_byte);
            }
            if depth_exceeded {
                builder.mark_depth_exceeded(node.start_byte());
            }
        }
        "assert_statement" | "raise_statement" => {
            let (mut walrus, mut depth_exceeded) = (Vec::new(), false);
            collect_python_header_walrus_events(node, src, d, &mut walrus, &mut depth_exceeded);
            for (name, end_byte) in walrus {
                builder.apply_shadow(&name, end_byte);
            }
            if depth_exceeded {
                builder.mark_depth_exceeded(node.start_byte());
            }
        }
        kind if is_python_control_flow(kind) => {
            push_timeline_control_flow(node, kind, d, src, builder, stack);
        }
        _ => {}
    }
}

fn push_timeline_control_flow<'tree>(
    node: Node<'tree>,
    kind: &str,
    d: usize,
    src: &[u8],
    builder: &mut TimelineBuilder,
    stack: &mut Vec<PyTimelineWalk<'tree>>,
) {
    let prev = builder.in_conditional;
    let except_aliases = apply_python_control_header_timeline_events(node, src, d, builder);
    if !except_aliases.is_empty() {
        stack.push(PyTimelineWalk::CondDel(except_aliases, node.end_byte()));
    }
    let uncond_field = match kind {
        "if_statement" | "while_statement" => Some("condition"),
        "for_statement" => Some("right"),
        "match_statement" => Some("subject"),
        _ => None,
    };
    if let Some(field) = uncond_field {
        let uncond: Vec<usize> = node
            .child_by_field_name(field)
            .into_iter()
            .map(|c| c.id())
            .collect();
        push_timeline_children_with_cond(node, d, prev, &uncond, stack);
    } else if kind == "try_statement" {
        let mut cur = node.walk();
        let uncond: Vec<usize> = node
            .children(&mut cur)
            .filter(|c| c.kind() == "finally_clause")
            .map(|c| c.id())
            .collect();
        push_timeline_children_with_cond(node, d, prev, &uncond, stack);
    } else if kind == "with_statement" {
        // Context manager `__exit__` can suppress exceptions, making the `with` body conditional.
        push_timeline_children_with_cond(node, d, prev, &[], stack);
    } else {
        let start = stack.len();
        let mut cur = node.walk();
        for child in node.children(&mut cur) {
            stack.push(PyTimelineWalk::Node(child, d + 1));
        }
        stack[start..].reverse();
    }
}

pub(crate) fn apply_python_import_map_to_frame(
    map: &mut BTreeMap<String, String>,
    shadowed: &mut HashSet<String>,
    class_cleared: &mut HashSet<String>,
    incoming: BTreeMap<String, String>,
) {
    for (k, v) in incoming {
        shadowed.remove(&k);
        if !k.contains('.') && v != k {
            remove_import_and_dotted_children(map, &k);
            class_cleared.insert(k.clone());
        }
        map.insert(k, v);
    }
}

#[cfg(test)]
pub(crate) fn extract_python_class_bindings_before(
    class_body: Node<'_>,
    src: &[u8],
    stop_before_byte: usize,
) -> PythonScopeBindings {
    build_python_class_timeline(class_body, src).materialize_before(stop_before_byte)
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/languages/python_class_scope.rs"]
mod tests;
