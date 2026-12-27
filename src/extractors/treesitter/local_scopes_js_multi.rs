use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use tree_sitter::Node;

use crate::errors::ClaimLockError;
use crate::extractors::languages::{
    is_ts_nested_type_root_with_ancestors, is_ts_type_export_specifier_ref_with_ancestors,
    node_text,
};

use super::callees::flatten_dot_chain;
use super::deps::DepSink;
use super::import_lookup::ImportLookup;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum JsMultiOrigin {
    Root,
    ScopeNode(usize),
}

#[derive(Debug, Default)]
struct CallSuffixSet {
    bare: bool,
    members: HashSet<String>,
}

/// Per-extraction memoization cache ensuring each `(origin, key)` ident and
/// `(origin, key, suffix)` call target list is expanded and charged at most once.
#[derive(Debug, Default)]
pub(super) struct JsMultiEmitCache {
    idents: HashMap<JsMultiOrigin, HashSet<String>>,
    calls: HashMap<JsMultiOrigin, HashMap<String, CallSuffixSet>>,
}

impl JsMultiEmitCache {
    pub(super) fn mark_ident(&mut self, origin: JsMultiOrigin, key: &str) -> bool {
        let set = self.idents.entry(origin).or_default();
        if set.contains(key) {
            return false;
        }
        set.insert(key.to_owned());
        true
    }

    pub(super) fn mark_call(
        &mut self,
        origin: JsMultiOrigin,
        key: &str,
        suffix: Option<&str>,
    ) -> bool {
        let by_key = self.calls.entry(origin).or_default();
        if let Some(entry) = by_key.get_mut(key) {
            return match suffix {
                None => !std::mem::replace(&mut entry.bare, true),
                Some(s) => {
                    if entry.members.contains(s) {
                        false
                    } else {
                        entry.members.insert(s.to_owned());
                        true
                    }
                }
            };
        }
        let mut entry = CallSuffixSet::default();
        match suffix {
            None => entry.bare = true,
            Some(s) => {
                entry.members.insert(s.to_owned());
            }
        }
        by_key.insert(key.to_owned(), entry);
        true
    }
}

pub(super) fn emit_js_multi_call_deps(
    node: Node<'_>,
    src: &[u8],
    active_imports: ImportLookup<'_>,
    sink: &mut DepSink<'_>,
) -> Result<(), ClaimLockError> {
    if !active_imports.has_js_multi_imports() {
        return Ok(());
    }
    let callee = match node.kind() {
        "call_expression" => node.child_by_field_name("function"),
        "new_expression" => node.child_by_field_name("constructor"),
        _ => None,
    };
    let Some(callee) = callee else {
        return Ok(());
    };
    if callee.kind() == "identifier" {
        let key = node_text(callee, src).trim();
        if key.is_empty() {
            return Ok(());
        }
        return emit_multi_call_targets(key, None, active_imports, sink);
    }
    let Some(chain) = flatten_dot_chain(callee, src) else {
        return Ok(());
    };
    let tail = match chain.len() {
        0 | 1 => None,
        2 => Some(Cow::Borrowed(chain[1].as_str())),
        _ => Some(Cow::Owned(chain[1..].join("."))),
    };
    emit_multi_call_targets(&chain[0], tail.as_deref(), active_imports, sink)
}

fn emit_multi_call_targets(
    key: &str,
    tail: Option<&str>,
    active_imports: ImportLookup<'_>,
    sink: &mut DepSink<'_>,
) -> Result<(), ClaimLockError> {
    let Some((origin, targets)) = active_imports.js_multi_targets_with_origin(key) else {
        return Ok(());
    };
    if !sink.mark_js_multi_call(origin, key, tail) {
        return Ok(());
    }
    sink.charge_visits(targets.len())?;
    for target in targets {
        let dep = match tail {
            Some(rest) => format!("call:{target}.{rest}"),
            None => format!("call:{target}"),
        };
        sink.insert(dep)?;
    }
    Ok(())
}

pub(super) fn emit_js_multi_ident_deps_with_ancestors(
    node: Node<'_>,
    ancestors: Option<&[Node<'_>]>,
    src: &[u8],
    active_imports: ImportLookup<'_>,
    sink: &mut DepSink<'_>,
) -> Result<(), ClaimLockError> {
    if !active_imports.has_js_multi_imports()
        || node.kind() == "type_identifier"
        || is_ts_nested_type_root_with_ancestors(node, ancestors)
        || is_ts_type_export_specifier_ref_with_ancestors(node, ancestors)
    {
        return Ok(());
    }
    let name = node_text(node, src).trim();
    if let Some((origin, targets)) = active_imports.js_multi_targets_with_origin(name) {
        if !sink.mark_js_multi_ident(origin, name) {
            return Ok(());
        }
        sink.charge_visits(targets.len())?;
        for target in targets {
            sink.insert(format!("import:{target}"))?;
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/treesitter/local_scopes_js_multi.rs"]
mod tests;
