use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashSet};

use tree_sitter::Node;

use crate::errors::ClaimLockError;
use crate::extractors::languages::{
    LanguageId, MAX_AST_DEPTH, is_ts_nested_type_root_with_ancestors,
    is_ts_type_export_specifier_ref_with_ancestors, is_ts_type_query_root_with_ancestors,
    node_text, strip_rust_raw_ident,
};

use super::deps_budget::pop_parent;
use super::is_js_ts_language;
use super::java_enclosing::JavaEnclosingScope;
use super::local_scopes::{FrameKeyLookup, LocalImportFrame, visible_local_frames_rev};
use super::local_scopes_js_multi::JsMultiOrigin;
use super::rust_local_shadows::{
    RustLocalShadows, RustNs, is_rust_macro_name, is_rust_type_or_path_root,
};
use super::rust_scopes::RustModScopes;

#[derive(Clone, Copy)]
pub(super) enum PyCondSource<'a> {
    Frame(&'a LocalImportFrame),
    Root(&'a BTreeMap<String, BTreeSet<String>>),
}

#[derive(Debug, Clone, Copy)]
pub(super) struct ImportLookup<'a> {
    map: &'a BTreeMap<String, String>,
    max_key_bytes: usize,
    max_dot_segments: usize,
    js_type_map: Option<&'a BTreeMap<String, String>>,
    js_multi_map: Option<&'a BTreeMap<String, Vec<String>>>,
    js_root_type_shadowed: Option<&'a HashSet<String>>,
    js_root_value_shadowed: Option<&'a HashSet<String>>,
    py_multi_map: Option<&'a BTreeMap<String, BTreeSet<String>>>,
    rust_scopes: Option<&'a RustModScopes<'a>>,
    rust_shadows: Option<&'a RustLocalShadows>,
    local_scopes: Option<&'a [LocalImportFrame]>,
    java_scope: Option<&'a JavaEnclosingScope>,
}

pub(super) fn compute_import_bounds(map: &BTreeMap<String, String>) -> (usize, usize) {
    let mut max_key_bytes = 0usize;
    let mut max_dot_segments = 0usize;
    for key in map.keys() {
        max_key_bytes = max_key_bytes.max(key.len());
        let segments = key.bytes().filter(|&b| b == b'.').count() + 1;
        max_dot_segments = max_dot_segments.max(segments);
    }
    (max_key_bytes, max_dot_segments)
}

pub(super) fn max_dot_segments_in_multi(map: &BTreeMap<String, BTreeSet<String>>) -> usize {
    map.keys()
        .map(|k| k.bytes().filter(|&b| b == b'.').count() + 1)
        .max()
        .unwrap_or(0)
}

impl<'a> ImportLookup<'a> {
    #[cfg(test)]
    pub(super) fn new(map: &'a BTreeMap<String, String>) -> Self {
        let (max_key_bytes, max_dot_segments) = compute_import_bounds(map);
        Self::from_parts(map, max_key_bytes, max_dot_segments)
    }

    pub(super) const fn from_parts(
        map: &'a BTreeMap<String, String>,
        max_key_bytes: usize,
        max_dot_segments: usize,
    ) -> Self {
        Self {
            map,
            max_key_bytes,
            max_dot_segments,
            js_type_map: None,
            js_multi_map: None,
            js_root_type_shadowed: None,
            js_root_value_shadowed: None,
            py_multi_map: None,
            rust_scopes: None,
            rust_shadows: None,
            local_scopes: None,
            java_scope: None,
        }
    }

    pub(super) const fn with_js_types(
        mut self,
        type_map: &'a BTreeMap<String, String>,
        type_shadowed: &'a HashSet<String>,
        value_shadowed: &'a HashSet<String>,
    ) -> Self {
        self.js_type_map = Some(type_map);
        self.js_root_type_shadowed = Some(type_shadowed);
        self.js_root_value_shadowed = Some(value_shadowed);
        self
    }

    pub(super) const fn with_js_multi(
        mut self,
        multi_map: &'a BTreeMap<String, Vec<String>>,
    ) -> Self {
        self.js_multi_map = Some(multi_map);
        self
    }

    pub(super) const fn with_py_multi(
        mut self,
        multi_map: &'a BTreeMap<String, BTreeSet<String>>,
    ) -> Self {
        self.py_multi_map = Some(multi_map);
        self
    }

    pub(super) fn has_js_multi_imports(&self) -> bool {
        self.js_multi_map.is_some_and(|m| !m.is_empty())
            || self.local_scopes.is_some_and(|frames| {
                visible_local_frames_rev(frames).any(|f| f.js_multi.is_some())
            })
    }

    pub(super) fn js_multi_targets_with_origin(
        &self,
        key: &str,
    ) -> Option<(JsMultiOrigin, &'a [String])> {
        if let Some(frames) = self.local_scopes {
            for frame in visible_local_frames_rev(frames) {
                if let Some((scope_id, ref multi)) = frame.js_multi
                    && let Some(targets) = multi.get(key)
                {
                    return Some((JsMultiOrigin::ScopeNode(scope_id), targets.as_slice()));
                }
                match frame.lookup_key(key) {
                    FrameKeyLookup::Import(_) | FrameKeyLookup::Shadowed => return None,
                    FrameKeyLookup::Global => break,
                    FrameKeyLookup::Miss => {}
                }
            }
        }
        self.js_multi_map
            .filter(|m| !m.is_empty())
            .and_then(|m| m.get(key))
            .map(|targets| (JsMultiOrigin::Root, targets.as_slice()))
    }

    #[cfg(test)]
    pub(super) fn js_multi_targets(&self, key: &str) -> Option<&'a [String]> {
        self.js_multi_targets_with_origin(key).map(|(_, t)| t)
    }

    pub(super) fn is_js_root_value_shadowed(&self, key: &str) -> bool {
        self.js_root_value_shadowed.is_some_and(|s| s.contains(key))
    }

    pub(super) const fn with_rust_scopes(mut self, scopes: &'a RustModScopes<'a>) -> Self {
        self.rust_scopes = Some(scopes);
        self
    }

    pub(super) const fn with_rust_shadows(mut self, shadows: Option<&'a RustLocalShadows>) -> Self {
        self.rust_shadows = shadows;
        self
    }

    pub(super) const fn with_local_scopes(mut self, scopes: &'a [LocalImportFrame]) -> Self {
        if !scopes.is_empty() {
            self.local_scopes = Some(scopes);
        }
        self
    }

    pub(super) const fn with_java_scope(mut self, scope: Option<&'a JavaEnclosingScope>) -> Self {
        self.java_scope = scope;
        self
    }

    pub(super) const fn java_scope(&self) -> Option<&'a JavaEnclosingScope> {
        self.java_scope
    }

    pub(super) fn is_shadowed(&self, key: &str) -> bool {
        if let Some(frames) = self.local_scopes {
            for frame in visible_local_frames_rev(frames) {
                match frame.lookup_key(key) {
                    FrameKeyLookup::Import(_) | FrameKeyLookup::Global => return false,
                    FrameKeyLookup::Shadowed => return true,
                    FrameKeyLookup::Miss => {}
                }
            }
        }
        self.is_js_root_value_shadowed(key)
    }

    pub(super) fn is_rust_value_shadowed(&self, key: &str) -> bool {
        self.rust_shadows
            .is_some_and(|s| s.has_any_value_shadow(key))
    }

    pub(super) fn is_rust_type_shadowed(&self, key: &str) -> bool {
        self.rust_shadows
            .is_some_and(|s| s.has_any_type_shadow(key))
    }

    pub(super) fn is_rust_macro_shadowed(&self, key: &str) -> bool {
        self.rust_shadows
            .is_some_and(|s| s.has_any_macro_shadow(key))
    }

    pub(super) fn max_dot_segments(&self) -> usize {
        self.local_scopes.map_or(self.max_dot_segments, |frames| {
            visible_local_frames_rev(frames).fold(self.max_dot_segments, |m, f| {
                m.max(f.effective_max_dot_segments())
            })
        })
    }

    pub(super) fn has_py_cond_imports(&self) -> bool {
        self.py_multi_map.is_some_and(|m| !m.is_empty())
            || self.local_scopes.is_some_and(|frames| {
                visible_local_frames_rev(frames).any(LocalImportFrame::has_py_cond_imports)
            })
    }

    pub(super) fn visit_py_cond_sources(
        &self,
        key: &str,
        mut f: impl FnMut(PyCondSource<'a>) -> Result<(), ClaimLockError>,
    ) -> Result<(), ClaimLockError> {
        let root = key.split('.').next().unwrap_or(key);
        let mut reached_module = true;
        if let Some(frames) = self.local_scopes {
            for frame in visible_local_frames_rev(frames) {
                if frame.has_py_cond_imports() {
                    f(PyCondSource::Frame(frame))?;
                }
                let lookup = match frame.lookup_key(key) {
                    FrameKeyLookup::Miss if root != key => frame.lookup_key(root),
                    other => other,
                };
                match lookup {
                    FrameKeyLookup::Global => break,
                    FrameKeyLookup::Shadowed | FrameKeyLookup::Import(_) => {
                        reached_module = false;
                        break;
                    }
                    FrameKeyLookup::Miss => {}
                }
            }
        }
        if reached_module && let Some(multi) = self.py_multi_map.filter(|m| !m.is_empty()) {
            f(PyCondSource::Root(multi))?;
        }
        Ok(())
    }

    pub(super) fn get(&self, key: &str) -> Option<&'a str> {
        if let Some(frames) = self.local_scopes {
            for frame in visible_local_frames_rev(frames) {
                match frame.lookup_key(key) {
                    FrameKeyLookup::Import(val) => return Some(val),
                    FrameKeyLookup::Global => break,
                    FrameKeyLookup::Shadowed => return None,
                    FrameKeyLookup::Miss => {}
                }
            }
        }
        self.map.get(key).map(String::as_str)
    }

    pub(super) fn get_type(&self, key: &str) -> Option<&'a str> {
        if let Some(frames) = self.local_scopes {
            for frame in visible_local_frames_rev(frames) {
                if frame.is_type_shadowed(key) {
                    return None;
                }
            }
        }
        if self.js_root_type_shadowed.is_some_and(|s| s.contains(key)) {
            return None;
        }
        self.js_type_map
            .and_then(|m| m.get(key))
            .or_else(|| self.map.get(key))
            .map(String::as_str)
    }

    pub(super) fn resolve_ident(&self, key: &str) -> Option<Cow<'a, str>> {
        if let Some(scopes) = self.rust_scopes {
            scopes.resolve_ident(key, RustNs::Value)
        } else {
            self.get(key).map(Cow::Borrowed)
        }
    }

    pub(super) fn is_rust_ns_shadowed(&self, key: &str, ns: RustNs) -> bool {
        match ns {
            RustNs::Value => self.is_rust_value_shadowed(key),
            RustNs::Type => self.is_rust_type_shadowed(key),
            RustNs::Macro => self.is_rust_macro_shadowed(key),
        }
    }

    pub(super) fn resolve_rust_ns_ident(&self, key: &str, ns: RustNs) -> Option<Cow<'a, str>> {
        if let Some(scopes) = self.rust_scopes {
            scopes.resolve_ident_first_filtered(key, ns, self.rust_shadows)
        } else {
            self.get(key).map(Cow::Borrowed)
        }
    }

    pub(super) fn resolve_rust_ns_ident_all(
        &self,
        key: &str,
        ns: RustNs,
    ) -> Option<Vec<Cow<'a, str>>> {
        if let Some(scopes) = self.rust_scopes {
            scopes
                .resolve_ident_calls_filtered(key, ns, self.rust_shadows)
                .filter(|v| !v.is_empty())
        } else {
            self.get(key).map(|c| vec![Cow::Borrowed(c)])
        }
    }

    pub(super) fn resolve_rust_scoped_all(&self, segments: &[&str], ns: RustNs) -> Vec<String> {
        if let Some(scopes) = self.rust_scopes {
            scopes.resolve_scoped_calls_filtered(segments, ns, self.rust_shadows)
        } else if let Some(&first) = segments.first()
            && let Some(canon) = self.get(first)
        {
            let rest = &segments[1..];
            vec![if rest.is_empty() {
                canon.to_owned()
            } else {
                format!("{canon}::{}", rest.join("::"))
            }]
        } else {
            Vec::new()
        }
    }

    pub(super) fn longest_dot_prefix<S: AsRef<str>>(
        &self,
        segs: &[S],
    ) -> Option<(usize, Cow<'a, str>)> {
        if segs.is_empty() {
            return None;
        }
        if self.rust_scopes.is_some() {
            return self
                .resolve_rust_ns_ident_all(segs[0].as_ref(), RustNs::Value)
                .and_then(|v| v.into_iter().next())
                .map(|c| (1, c));
        }
        if let Some(frames) = self.local_scopes {
            let first = segs[0].as_ref();
            for frame in visible_local_frames_rev(frames) {
                match frame.lookup_key(first) {
                    FrameKeyLookup::Global => break,
                    FrameKeyLookup::Shadowed => return None,
                    FrameKeyLookup::Import(_) | FrameKeyLookup::Miss => {}
                }
                let map_best = longest_dot_prefix_in_map(
                    &frame.map,
                    frame.max_key_bytes,
                    frame.max_dot_segments,
                    segs,
                );
                let tl_best = frame.longest_timeline_dot_prefix(segs);
                let best = match (map_best, tl_best) {
                    (Some(m), Some(t)) => Some(if m.0 >= t.0 { m } else { t }),
                    (Some(m), None) => Some(m),
                    (None, Some(t)) => Some(t),
                    (None, None) => None,
                };
                if let Some((n, canon)) = best {
                    return Some((n, Cow::Borrowed(canon)));
                }
            }
        }
        longest_dot_prefix_in_map(self.map, self.max_key_bytes, self.max_dot_segments, segs)
            .map(|(n, canon)| (n, Cow::Borrowed(canon)))
    }
}

fn longest_dot_prefix_in_map<'a, S: AsRef<str>>(
    map: &'a BTreeMap<String, String>,
    max_key_bytes: usize,
    max_dot_segments: usize,
    segs: &[S],
) -> Option<(usize, &'a str)> {
    if map.is_empty() || segs.is_empty() {
        return None;
    }
    if max_dot_segments <= 1 || segs.len() == 1 {
        let first = segs[0].as_ref();
        if first.len() > max_key_bytes {
            return None;
        }
        return map.get(first).map(|canon| (1, canon.as_str()));
    }
    let mut buf = String::new();
    let mut best = None;
    for (idx, seg) in segs.iter().enumerate() {
        if idx >= max_dot_segments {
            break;
        }
        let part = seg.as_ref();
        let extra = usize::from(idx > 0).saturating_add(part.len());
        if buf.len().saturating_add(extra) > max_key_bytes {
            break;
        }
        if idx > 0 {
            buf.push('.');
        }
        buf.push_str(part);
        if let Some(canon) = map.get(buf.as_str()) {
            best = Some((idx + 1, canon.as_str()));
        }
    }
    best
}

#[cfg(test)]
pub(super) fn resolve_import_reference(
    lang_id: LanguageId,
    node: Node<'_>,
    src: &[u8],
    imports: ImportLookup<'_>,
) -> Option<String> {
    resolve_import_reference_with_ancestors(lang_id, node, None, src, imports)
}

pub(super) fn resolve_import_reference_with_ancestors(
    lang_id: LanguageId,
    node: Node<'_>,
    ancestors: Option<&[Node<'_>]>,
    src: &[u8],
    imports: ImportLookup<'_>,
) -> Option<String> {
    let root_name = node_text(node, src).trim();
    if root_name.is_empty() {
        return None;
    }
    if lang_id == LanguageId::Rust {
        let norm = strip_rust_raw_ident(root_name);
        let ns = if is_rust_macro_name(node) {
            RustNs::Macro
        } else if is_rust_type_or_path_root(node) {
            RustNs::Type
        } else {
            RustNs::Value
        };
        return imports.resolve_rust_ns_ident(norm, ns).map(Cow::into_owned);
    }
    if is_js_ts_language(lang_id) {
        if node.kind() == "type_identifier"
            || is_ts_nested_type_root_with_ancestors(node, ancestors)
            || is_ts_type_export_specifier_ref_with_ancestors(node, ancestors)
        {
            return imports.get_type(root_name).map(str::to_owned);
        }
        if is_ts_type_query_root_with_ancestors(node, ancestors) {
            return imports
                .resolve_ident(root_name)
                .map(Cow::into_owned)
                .or_else(|| {
                    (!imports.is_shadowed(root_name)
                        && !imports.is_js_root_value_shadowed(root_name))
                    .then(|| imports.get_type(root_name).map(str::to_owned))
                    .flatten()
                });
        }
    }
    if lang_id == LanguageId::Python && imports.max_dot_segments() > 1 {
        return resolve_python_dotted_import(node, ancestors, root_name, src, imports);
    }
    imports.resolve_ident(root_name).map(Cow::into_owned)
}

pub(super) fn collect_python_dotted_parts<'a>(
    node: Node<'_>,
    ancestors: Option<&[Node<'_>]>,
    root_name: &'a str,
    src: &'a [u8],
    max_segs: usize,
) -> Vec<&'a str> {
    let mut parts = vec![root_name];
    if max_segs <= 1 {
        return parts;
    }
    let (Some(mut parent), mut rest) = pop_parent(node, ancestors) else {
        return parts;
    };
    if parent.kind() == "dotted_name" {
        let mut cursor = parent.walk();
        for child in parent.named_children(&mut cursor) {
            if child.id() == node.id() || child.kind() != "identifier" {
                continue;
            }
            let text = node_text(child, src).trim();
            if !text.is_empty() {
                parts.push(text);
                if parts.len() >= max_segs {
                    break;
                }
            }
        }
        return parts;
    }
    let mut current = node;
    let mut climbed = 0usize;
    let mut paren_steps = 0usize;
    loop {
        while parent.kind() == "parenthesized_expression" {
            if paren_steps >= MAX_AST_DEPTH {
                return parts;
            }
            paren_steps += 1;
            current = parent;
            let (Some(next_parent), next_rest) = pop_parent(current, rest) else {
                return parts;
            };
            parent = next_parent;
            rest = next_rest;
        }
        if parent.kind() != "attribute"
            || parent
                .child_by_field_name("object")
                .is_none_or(|obj| obj.id() != current.id())
        {
            break;
        }
        climbed += 1;
        if let Some(attr) = parent.child_by_field_name("attribute") {
            let attr_text = node_text(attr, src).trim();
            if !attr_text.is_empty() {
                parts.push(attr_text);
            }
        }
        if parts.len() >= max_segs || climbed >= max_segs {
            break;
        }
        current = parent;
        let (Some(next_parent), next_rest) = pop_parent(current, rest) else {
            break;
        };
        parent = next_parent;
        rest = next_rest;
    }
    parts
}

fn resolve_python_dotted_import(
    node: Node<'_>,
    ancestors: Option<&[Node<'_>]>,
    root_name: &str,
    src: &[u8],
    imports: ImportLookup<'_>,
) -> Option<String> {
    let parts =
        collect_python_dotted_parts(node, ancestors, root_name, src, imports.max_dot_segments());
    imports
        .longest_dot_prefix(&parts)
        .map(|(_, canonical)| canonical.into_owned())
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/treesitter/import_lookup.rs"]
mod tests;
