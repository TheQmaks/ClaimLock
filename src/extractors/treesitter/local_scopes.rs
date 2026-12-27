use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::Arc;

use tree_sitter::Node;

use crate::errors::ClaimLockError;
use crate::extractors::languages::{
    LanguageId, MAX_AST_DEPTH, PyClassNameAction, PyClassTimeline,
    collect_go_expr_list_ident_names, collect_go_fn_body_param_names,
    collect_go_prior_scope_bindings, collect_go_spec_names, collect_go_type_param_names,
    collect_go_type_switch_alias, go_scope_has_local_bindings, is_go_lexical_scope_node,
    is_go_short_decl_clause, remove_import_and_dotted_children,
};

use super::deps::{DepAccum, DepSink, DepWalkEvent, ast_depth_error};
use super::import_lookup::compute_import_bounds;
use super::local_scopes_js::{build_js_enclosing_scopes, try_enter_js_local_scope};
use super::local_scopes_py::{build_python_enclosing_scopes, try_enter_python_local_scope};
use super::local_scopes_py_class::remove_cond_import_and_dotted_children;
use super::{ExtractionBudget, ParsedSource, is_js_ts_language};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FrameKeyLookup<'a> {
    Import(&'a str),
    Global,
    Shadowed,
    Miss,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) enum LocalFrameKind {
    #[default]
    Normal,
    Class,
    ClassOverlay,
    TypeParam,
}

#[derive(Debug, Default)]
pub(super) struct LocalImportFrame {
    pub(super) map: BTreeMap<String, String>,
    pub(super) cond_imports: BTreeMap<String, BTreeSet<String>>,
    pub(super) cond_imports_version: usize,
    pub(super) class_origin_id: usize,
    pub(super) max_key_bytes: usize,
    pub(super) max_dot_segments: usize,
    pub(super) cond_max_dot_segments: usize,
    pub(super) wildcards: Vec<String>,
    pub(super) wildcards_emitted: bool,
    pub(super) timeline_wc_end: usize,
    pub(super) shadowed: HashSet<String>,
    pub(super) shared_shadowed: Option<Arc<HashSet<String>>>,
    pub(super) type_shadowed: HashSet<String>,
    pub(super) shared_type_shadowed: Option<Arc<HashSet<String>>>,
    pub(super) globals: HashSet<String>,
    pub(super) nonlocals: HashSet<String>,
    pub(super) class_cleared: HashSet<String>,
    pub(super) class_timeline: Option<(Arc<PyClassTimeline>, usize)>,
    pub(super) class_cond_depth: usize,
    pub(super) js_multi: Option<(usize, BTreeMap<String, Vec<String>>)>,
    pub(super) kind: LocalFrameKind,
}

impl LocalImportFrame {
    pub(super) fn from_parts(
        map: BTreeMap<String, String>,
        wildcards: Vec<String>,
        shadowed: HashSet<String>,
        globals: HashSet<String>,
        is_class: bool,
    ) -> Self {
        let (max_key_bytes, max_dot_segments) = compute_import_bounds(&map);
        Self {
            map,
            max_key_bytes,
            max_dot_segments,
            wildcards,
            shadowed,
            globals,
            kind: if is_class {
                LocalFrameKind::Class
            } else {
                LocalFrameKind::Normal
            },
            ..Self::default()
        }
    }

    pub(super) fn shared_shadow(shared: Arc<HashSet<String>>) -> Self {
        Self {
            shared_shadowed: Some(shared),
            ..Self::default()
        }
    }

    pub(super) fn for_py_class_timeline(
        timeline: Arc<PyClassTimeline>,
        stop_before_byte: usize,
        include_wildcards: bool,
    ) -> Self {
        let timeline_wc_end = if include_wildcards {
            timeline.unique_wildcard_count_before(stop_before_byte)
        } else {
            0
        };
        Self {
            max_dot_segments: timeline.max_dot_segments,
            timeline_wc_end,
            class_timeline: Some((timeline, stop_before_byte)),
            kind: LocalFrameKind::Class,
            ..Self::default()
        }
    }

    fn timeline_wildcards(&self) -> &[(usize, String)] {
        match self.class_timeline.as_ref() {
            Some((tl, _)) if self.timeline_wc_end > 0 => {
                &tl.unique_wildcards[..self.timeline_wc_end]
            }
            _ => &[],
        }
    }

    fn has_unemitted_wildcards(&self) -> bool {
        !self.wildcards_emitted && (!self.wildcards.is_empty() || self.timeline_wc_end > 0)
    }

    pub(super) fn with_type_shadowed(mut self, type_shadowed: HashSet<String>) -> Self {
        self.type_shadowed = type_shadowed;
        self
    }

    pub(super) fn type_params(shadowed: HashSet<String>) -> Self {
        Self {
            shadowed,
            kind: LocalFrameKind::TypeParam,
            ..Self::default()
        }
    }

    pub(super) fn is_name_shadowed(&self, name: &str) -> bool {
        self.shadowed.contains(name)
            || self
                .shared_shadowed
                .as_ref()
                .is_some_and(|s| s.contains(name))
    }

    pub(super) fn is_type_shadowed(&self, name: &str) -> bool {
        self.type_shadowed.contains(name)
            || self
                .shared_type_shadowed
                .as_ref()
                .is_some_and(|s| s.contains(name))
    }

    pub(super) fn effective_max_dot_segments(&self) -> usize {
        self.max_dot_segments.max(self.cond_max_dot_segments).max(
            self.class_timeline
                .as_ref()
                .map_or(0, |(tl, _)| tl.max_dot_segments),
        )
    }

    pub(super) fn is_class_global(&self, name: &str) -> bool {
        self.globals.contains(name)
            || (!self.class_cleared.contains(name)
                && self.class_timeline.as_ref().is_some_and(|(tl, stop)| {
                    matches!(tl.lookup(name, *stop), Some(PyClassNameAction::Global))
                }))
    }

    pub(super) fn is_class_nonlocal(&self, name: &str) -> bool {
        self.nonlocals.contains(name)
            || (!self.class_cleared.contains(name)
                && self.class_timeline.as_ref().is_some_and(|(tl, stop)| {
                    matches!(tl.lookup(name, *stop), Some(PyClassNameAction::Nonlocal))
                }))
    }

    pub(super) fn has_py_cond_imports(&self) -> bool {
        !self.cond_imports.is_empty()
            || self
                .class_timeline
                .as_ref()
                .is_some_and(|(tl, _)| !tl.cond_imports.is_empty())
    }

    pub(super) fn lookup_key(&self, key: &str) -> FrameKeyLookup<'_> {
        if let Some(val) = self.map.get(key) {
            return FrameKeyLookup::Import(val.as_str());
        }
        let root = key.split('.').next().unwrap_or(key);
        if self.globals.contains(key) || (root != key && self.globals.contains(root)) {
            return FrameKeyLookup::Global;
        }
        if self.nonlocals.contains(key) || (root != key && self.nonlocals.contains(root)) {
            return FrameKeyLookup::Miss;
        }
        if self.is_name_shadowed(key) || (root != key && self.is_name_shadowed(root)) {
            return FrameKeyLookup::Shadowed;
        }
        if let Some((ref tl, stop_before)) = self.class_timeline
            && !self.class_cleared.contains(key)
            && !self.class_cleared.contains(root)
        {
            if root != key
                && let Some(action) = tl.lookup(root, stop_before)
            {
                match action {
                    PyClassNameAction::Global => return FrameKeyLookup::Global,
                    PyClassNameAction::Shadow => return FrameKeyLookup::Shadowed,
                    PyClassNameAction::Import(_)
                    | PyClassNameAction::Del
                    | PyClassNameAction::Nonlocal => {}
                }
            }
            if let Some(action) = tl.lookup(key, stop_before) {
                return match action {
                    PyClassNameAction::Import(v) => FrameKeyLookup::Import(v.as_str()),
                    PyClassNameAction::Global => FrameKeyLookup::Global,
                    PyClassNameAction::Shadow => FrameKeyLookup::Shadowed,
                    PyClassNameAction::Del | PyClassNameAction::Nonlocal => FrameKeyLookup::Miss,
                };
            }
        }
        FrameKeyLookup::Miss
    }

    pub(super) fn longest_timeline_dot_prefix<S: AsRef<str>>(
        &self,
        segs: &[S],
    ) -> Option<(usize, &str)> {
        let (tl, stop_before) = self.class_timeline.as_ref()?;
        if tl.max_dot_segments == 0 || segs.is_empty() {
            return None;
        }
        let first = segs[0].as_ref();
        if self.class_cleared.contains(first) {
            return None;
        }
        if tl.max_dot_segments == 1 || segs.len() == 1 {
            return match tl.lookup(first, *stop_before) {
                Some(PyClassNameAction::Import(canon)) => Some((1, canon.as_str())),
                _ => None,
            };
        }
        let mut buf = String::new();
        let mut best = None;
        for (idx, seg) in segs.iter().enumerate() {
            if idx >= tl.max_dot_segments {
                break;
            }
            if idx > 0 {
                buf.push('.');
            }
            buf.push_str(seg.as_ref());
            if let Some(PyClassNameAction::Import(canon)) = tl.lookup(buf.as_str(), *stop_before) {
                best = Some((idx + 1, canon.as_str()));
            }
        }
        best
    }

    pub(super) fn refresh_bounds_if_removed(&mut self, removed: bool) {
        if self.map.is_empty() {
            self.max_key_bytes = 0;
            self.max_dot_segments = 0;
        } else if removed {
            (self.max_key_bytes, self.max_dot_segments) = compute_import_bounds(&self.map);
        }
    }

    pub(super) fn apply_local_shadow(&mut self, names: Vec<String>) {
        let mut removed = false;
        let mut cond_changed = false;
        for name in names {
            removed |= remove_import_and_dotted_children(&mut self.map, &name);
            if !self.cond_imports.is_empty() {
                cond_changed |=
                    remove_cond_import_and_dotted_children(&mut self.cond_imports, &name);
            }
            if self.class_timeline.is_some() {
                cond_changed |= self.class_cleared.insert(name.clone());
            }
            self.shadowed.insert(name);
        }
        if cond_changed {
            self.bump_cond_imports_version();
        }
        self.refresh_bounds_if_removed(removed);
    }
}

pub(super) fn visible_local_frames_rev(
    frames: &[LocalImportFrame],
) -> impl Iterator<Item = &LocalImportFrame> {
    let mut class_masked = false;
    frames.iter().rev().filter(move |frame| match frame.kind {
        LocalFrameKind::Normal => {
            class_masked = true;
            true
        }
        LocalFrameKind::TypeParam => true,
        LocalFrameKind::Class => {
            let visible = !class_masked;
            class_masked = true;
            visible
        }
        LocalFrameKind::ClassOverlay => !class_masked,
    })
}

fn visible_class_frame_idx(frames: &[LocalImportFrame]) -> Option<usize> {
    for (idx, frame) in frames.iter().enumerate().rev() {
        match frame.kind {
            LocalFrameKind::Class => return Some(idx),
            LocalFrameKind::Normal => return None,
            LocalFrameKind::TypeParam | LocalFrameKind::ClassOverlay => {}
        }
    }
    None
}

fn visible_class_floor(frames: &[LocalImportFrame]) -> usize {
    frames
        .iter()
        .rposition(|f| matches!(f.kind, LocalFrameKind::Normal | LocalFrameKind::Class))
        .unwrap_or(0)
}

pub(super) fn has_visible_class_frame(frames: &[LocalImportFrame]) -> bool {
    visible_class_frame_idx(frames).is_some()
}

pub(super) fn visible_class_frame(frames: &[LocalImportFrame]) -> Option<&LocalImportFrame> {
    visible_class_frame_idx(frames).map(|idx| &frames[idx])
}

pub(super) fn visible_class_frame_mut(
    frames: &mut [LocalImportFrame],
) -> Option<&mut LocalImportFrame> {
    let idx = visible_class_frame_idx(frames)?;
    Some(&mut frames[idx])
}

pub(super) fn build_local_enclosing_scopes(
    parsed: &ParsedSource,
    sym_node: Node<'_>,
    target_label: &str,
    budget: &mut ExtractionBudget,
) -> Result<Vec<LocalImportFrame>, ClaimLockError> {
    let lang_id = parsed.lang_id();
    if lang_id == LanguageId::Python {
        build_python_enclosing_scopes(parsed, sym_node, target_label, budget)
    } else if is_js_ts_language(lang_id) {
        build_js_enclosing_scopes(parsed, sym_node, target_label, budget)
    } else if lang_id == LanguageId::Go {
        build_go_enclosing_scopes(parsed, sym_node, target_label)
    } else {
        Ok(Vec::new())
    }
}

pub(super) fn has_active_local_wildcards(frames: &[LocalImportFrame]) -> bool {
    visible_local_frames_rev(frames).any(LocalImportFrame::has_unemitted_wildcards)
}

pub(super) fn emit_active_local_wildcards(
    frames: &mut [LocalImportFrame],
    sink: &mut DepSink<'_>,
) -> Result<(), ClaimLockError> {
    let class_visible_from = visible_class_floor(frames);
    for (idx, frame) in frames.iter_mut().enumerate() {
        let visible = idx >= class_visible_from
            || !matches!(
                frame.kind,
                LocalFrameKind::Class | LocalFrameKind::ClassOverlay
            );
        if !visible || !frame.has_unemitted_wildcards() {
            continue;
        }
        for (_, w) in frame.timeline_wildcards() {
            sink.insert(format!("import:{w}"))?;
        }
        for w in &frame.wildcards {
            sink.insert(format!("import:{w}"))?;
        }
        frame.wildcards_emitted = true;
    }
    Ok(())
}

pub(super) fn try_enter_local_scope<'tree>(
    acc: &mut DepAccum<'_>,
    local_scopes: &mut Vec<LocalImportFrame>,
    node: Node<'tree>,
    depth: usize,
    parent: Option<Node<'tree>>,
    stack: &mut Vec<DepWalkEvent<'tree>>,
) -> Result<bool, ClaimLockError> {
    let lang_id = acc.parsed.lang_id();
    if lang_id == LanguageId::Python {
        return try_enter_python_local_scope(acc, local_scopes, node, parent, depth, stack);
    }
    if is_js_ts_language(lang_id) {
        return try_enter_js_local_scope(acc, local_scopes, node, depth, parent, stack);
    }
    if lang_id == LanguageId::Go {
        return Ok(try_enter_go_local_scope(
            acc.parsed.source_bytes(),
            local_scopes,
            node,
            parent,
            depth,
            stack,
        ));
    }
    Ok(false)
}

pub(super) fn check_scope_limits(
    depth_exceeded: bool,
    exhausted: bool,
    target_label: &str,
) -> Result<(), ClaimLockError> {
    if depth_exceeded {
        return Err(ast_depth_error(target_label));
    }
    if exhausted {
        return Err(ClaimLockError::broken_target(
            target_label,
            "target function imports exceed extraction budget",
        ));
    }
    Ok(())
}

pub(super) fn push_children_rev<'tree>(
    node: Node<'tree>,
    next_depth: usize,
    skip_id: Option<usize>,
    stack: &mut Vec<DepWalkEvent<'tree>>,
) {
    let start = stack.len();
    let mut cur = node.walk();
    for child in node.children(&mut cur) {
        if Some(child.id()) != skip_id {
            stack.push(DepWalkEvent::Enter(child, next_depth));
        }
    }
    stack[start..].reverse();
}

pub(super) fn push_body_with_shadow_frame<'tree>(
    owner: Node<'tree>,
    body: Node<'tree>,
    shadowed: HashSet<String>,
    depth: usize,
    stack: &mut Vec<DepWalkEvent<'tree>>,
) {
    let frame = LocalImportFrame {
        shadowed,
        ..LocalImportFrame::default()
    };
    stack.push(DepWalkEvent::PopLocalScope);
    stack.push(DepWalkEvent::Enter(body, depth + 1));
    stack.push(DepWalkEvent::PushLocalFrame(Box::new(frame)));
    push_children_rev(owner, depth + 1, Some(body.id()), stack);
}

pub(super) fn charge_and_emit_scope_imports(
    acc: &mut DepAccum<'_>,
    map_len: usize,
    all: &BTreeSet<String>,
) -> Result<(), ClaimLockError> {
    if !all.is_empty() {
        acc.budget
            .charge_visits(map_len.saturating_add(all.len()), acc.target_label)?;
        for imp in all {
            acc.insert_dep(format!("import:{imp}"))?;
        }
    }
    Ok(())
}

fn build_go_enclosing_scopes(
    parsed: &ParsedSource,
    sym_node: Node<'_>,
    target_label: &str,
) -> Result<Vec<LocalImportFrame>, ClaimLockError> {
    let src = parsed.source_bytes();
    let sym_start = sym_node.start_byte();
    let mut frames = Vec::new();
    let mut cur = sym_node.parent();
    let mut depth = 0usize;
    while let Some(node) = cur {
        if depth > MAX_AST_DEPTH {
            return Err(ast_depth_error(target_label));
        }
        let mut shadowed = HashSet::new();
        match node.kind() {
            "function_declaration" | "method_declaration" | "func_literal" => {
                collect_go_type_param_names(node, src, &mut shadowed);
                if node
                    .child_by_field_name("body")
                    .is_some_and(|b| b.start_byte() <= sym_start && sym_start < b.end_byte())
                {
                    collect_go_fn_body_param_names(node, src, &mut shadowed);
                }
            }
            "type_spec" | "type_alias" => collect_go_type_param_names(node, src, &mut shadowed),
            kind if is_go_lexical_scope_node(kind) => {
                collect_go_prior_scope_bindings(node, src, sym_start, &mut shadowed);
            }
            _ => {}
        }
        if !shadowed.is_empty() {
            frames.push(LocalImportFrame {
                shadowed,
                ..LocalImportFrame::default()
            });
        }
        cur = node.parent();
        depth += 1;
    }
    frames.reverse();
    Ok(frames)
}

fn try_enter_go_local_scope<'tree>(
    src: &[u8],
    local_scopes: &mut [LocalImportFrame],
    node: Node<'tree>,
    known_parent: Option<Node<'tree>>,
    depth: usize,
    stack: &mut Vec<DepWalkEvent<'tree>>,
) -> bool {
    match node.kind() {
        "function_declaration" | "method_declaration" | "func_literal" => {
            enter_go_fn_scope(src, node, depth, stack)
        }
        "type_spec" | "type_alias" => {
            enter_go_type_spec_scope(src, local_scopes, node, depth, stack)
        }
        kind if is_go_lexical_scope_node(kind) && go_scope_has_local_bindings(node) => {
            stack.push(DepWalkEvent::PopLocalScope);
            if matches!(kind, "type_case" | "default_case")
                && let Some(parent) = known_parent.or_else(|| node.parent())
                && parent.kind() == "type_switch_statement"
            {
                let mut aliases = HashSet::new();
                collect_go_type_switch_alias(parent, src, &mut aliases);
                if !aliases.is_empty() {
                    push_go_type_case_children(node, aliases, depth, stack);
                    stack.push(DepWalkEvent::PushLocalFrame(Box::default()));
                    return true;
                }
            }
            push_children_rev(node, depth + 1, None, stack);
            stack.push(DepWalkEvent::PushLocalFrame(Box::default()));
            true
        }
        "short_var_declaration" | "range_clause" | "receive_statement"
            if !local_scopes.is_empty()
                && (node.kind() == "short_var_declaration" || is_go_short_decl_clause(node)) =>
        {
            let mut names = HashSet::new();
            if let Some(left) = node.child_by_field_name("left") {
                collect_go_expr_list_ident_names(left, src, &mut names);
            }
            if names.is_empty() {
                return false;
            }
            stack.push(DepWalkEvent::ApplyLocalShadow(names.into_iter().collect()));
            push_children_rev(node, depth + 1, None, stack);
            true
        }
        "type_switch_guard" if !local_scopes.is_empty() => {
            let mut names = HashSet::new();
            collect_go_type_switch_alias(node, src, &mut names);
            if names.is_empty() {
                return false;
            }
            stack.push(DepWalkEvent::ApplyLocalShadow(names.into_iter().collect()));
            push_children_rev(node, depth + 1, None, stack);
            true
        }
        "var_spec" | "const_spec" if !local_scopes.is_empty() => {
            let mut names = HashSet::new();
            collect_go_spec_names(node, src, &mut names);
            if names.is_empty() {
                return false;
            }
            stack.push(DepWalkEvent::ApplyLocalShadow(names.into_iter().collect()));
            push_children_rev(node, depth + 1, None, stack);
            true
        }
        _ => false,
    }
}

fn push_go_type_case_children<'tree>(
    case_node: Node<'tree>,
    aliases: HashSet<String>,
    depth: usize,
    stack: &mut Vec<DepWalkEvent<'tree>>,
) {
    let type_ids: HashSet<usize> = {
        let mut tcur = case_node.walk();
        case_node
            .children_by_field_name("type", &mut tcur)
            .map(|n| n.id())
            .collect()
    };
    let start = stack.len();
    let mut cur = case_node.walk();
    for child in case_node.children(&mut cur) {
        if type_ids.contains(&child.id()) {
            stack.push(DepWalkEvent::Enter(child, depth + 1));
        }
    }
    stack.push(DepWalkEvent::ApplyLocalShadow(
        aliases.into_iter().collect(),
    ));
    let mut bcur = case_node.walk();
    for child in case_node.children(&mut bcur) {
        if !type_ids.contains(&child.id()) {
            stack.push(DepWalkEvent::Enter(child, depth + 1));
        }
    }
    stack[start..].reverse();
}

fn enter_go_fn_scope<'tree>(
    src: &[u8],
    node: Node<'tree>,
    depth: usize,
    stack: &mut Vec<DepWalkEvent<'tree>>,
) -> bool {
    let mut tp = HashSet::new();
    collect_go_type_param_names(node, src, &mut tp);
    let mut body_params = HashSet::new();
    collect_go_fn_body_param_names(node, src, &mut body_params);
    let body = node.child_by_field_name("body");
    if tp.is_empty() && (body_params.is_empty() || body.is_none()) {
        return false;
    }
    if !tp.is_empty() {
        stack.push(DepWalkEvent::PopLocalScope);
    }
    if let Some(body_node) = body
        && !body_params.is_empty()
    {
        push_body_with_shadow_frame(node, body_node, body_params, depth, stack);
    } else {
        push_children_rev(node, depth + 1, None, stack);
    }
    if !tp.is_empty() {
        stack.push(DepWalkEvent::PushLocalFrame(Box::new(
            LocalImportFrame::type_params(tp),
        )));
    }
    true
}

fn enter_go_type_spec_scope<'tree>(
    src: &[u8],
    local_scopes: &mut [LocalImportFrame],
    node: Node<'tree>,
    depth: usize,
    stack: &mut Vec<DepWalkEvent<'tree>>,
) -> bool {
    if let Some(frame) = local_scopes.last_mut() {
        let mut names = HashSet::new();
        collect_go_spec_names(node, src, &mut names);
        if !names.is_empty() {
            frame.apply_local_shadow(names.into_iter().collect());
        }
    }
    let mut tp = HashSet::new();
    collect_go_type_param_names(node, src, &mut tp);
    if tp.is_empty() {
        return false;
    }
    stack.push(DepWalkEvent::PopLocalScope);
    push_children_rev(node, depth + 1, None, stack);
    stack.push(DepWalkEvent::PushLocalFrame(Box::new(
        LocalImportFrame::type_params(tp),
    )));
    true
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/treesitter/local_scopes.rs"]
mod tests;
