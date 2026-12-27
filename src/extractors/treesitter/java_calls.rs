use std::collections::HashSet;

use tree_sitter::Node;

use crate::errors::ClaimLockError;
use crate::extractors::languages::{CachedSymbolIndex, LanguageId, node_text};

use super::ParsedSource;
use super::callees::{
    MAX_DOT_CHAIN_SEGMENTS, canonicalize_dot_receiver_and_method_opts, collect_java_type_segments,
    flatten_dot_chain, strip_static_import_prefix,
};
use super::deps_budget::{DepSink, pop_parent};
use super::import_lookup::ImportLookup;
use super::java_enclosing::JavaEnclosingScope;
use super::java_scope::{
    is_java_type_only_ident, java_has_super_child, java_qualified_new_receiver,
    split_java_method_reference,
};
use super::noise::{PRESERVED_RECEIVERS, is_builtin_noise_call};

#[derive(Clone, Copy, PartialEq, Eq)]
enum JavaQualMode {
    TypeOnly,
    Ambiguous,
    ExprOnly,
}

pub(super) fn java_chain_is_type_only(chain: &[String]) -> bool {
    chain.len() >= 2
        && chain[1..]
            .iter()
            .any(|seg| matches!(seg.as_str(), "this" | "super"))
}

pub(super) fn canonicalize_java_qual_new_receiver(
    receiver: Node<'_>,
    target: &str,
    src: &[u8],
    imports: ImportLookup<'_>,
) -> Option<String> {
    if target.is_empty() {
        return None;
    }
    let Some(mut chain) = flatten_dot_chain(receiver, src) else {
        return Some(format!("*.{target}"));
    };
    if java_chain_is_type_only(&chain) {
        return canonicalize_dot_receiver_and_method_opts(
            receiver,
            target,
            src,
            imports,
            true,
            true,
            &[],
        );
    }
    if chain.len() >= 2 {
        return canonicalize_dot_receiver_and_method_opts(
            receiver,
            target,
            src,
            imports,
            true,
            false,
            &[],
        );
    }
    // Per JLS §15.9 / §6.5.6.1, a direct qualified `new` receiver (`Holder.new Inner()`) is
    // strictly an ExpressionName. Static imports are emitted by `emit_multi_static_for_root`.
    if PRESERVED_RECEIVERS.contains(&chain[0].as_str()) {
        chain.push(target.to_owned());
        return Some(chain.join("."));
    }
    Some(format!("*.{target}"))
}

#[derive(Default)]
pub(super) struct JavaStaticEmitState<'src> {
    calls: HashSet<&'src str>,
    imports: HashSet<&'src str>,
    receivers: HashSet<String>,
}

pub(super) struct JavaEmitCtx<'a, 'src> {
    pub(super) parsed: &'a ParsedSource,
    pub(super) src: &'src [u8],
    pub(super) symbol_index: &'a CachedSymbolIndex,
    pub(super) java_scope: Option<&'a JavaEnclosingScope>,
    pub(super) static_state: &'a mut JavaStaticEmitState<'src>,
}

fn emit_multi_static_for_root(
    ctx: &mut JavaEmitCtx<'_, '_>,
    root: &str,
    tail: &str,
    mode: JavaQualMode,
    sink: &mut DepSink<'_>,
) -> Result<bool, ClaimLockError> {
    let has_type_imp = ctx.parsed.java_type_imports().contains_key(root);
    if mode == JavaQualMode::TypeOnly && has_type_imp {
        return Ok(false);
    }
    let Some(statics) = ctx.parsed.java_static_imports().get(root) else {
        return Ok(false);
    };
    if statics.is_empty() {
        return Ok(false);
    }
    let shadowed_val =
        mode != JavaQualMode::TypeOnly && ctx.java_scope.is_some_and(|s| s.has_value(root));
    if shadowed_val {
        return Ok(false);
    }
    let shadowed_class = ctx.java_scope.is_some_and(|s| s.has_type(root));
    let shadowed_tp = ctx.java_scope.is_some_and(|s| s.has_type_param(root));
    let shadowed_type = shadowed_class || shadowed_tp;
    if mode == JavaQualMode::TypeOnly && shadowed_type {
        return Ok(false);
    }
    if mode != JavaQualMode::ExprOnly && !has_type_imp && !shadowed_type && statics.len() <= 1 {
        return Ok(false);
    }
    let suppress_fallback = match mode {
        JavaQualMode::ExprOnly | JavaQualMode::TypeOnly => true,
        // Per JLS §6.5.2, a static-imported field beats `<Foo>`, member `static class Foo`, and
        // local `class Foo` in ambiguous qualifiers; keep `call:Foo.bar` only for real types.
        JavaQualMode::Ambiguous => !shadowed_class && (shadowed_tp || !has_type_imp),
    };
    let dedup_key = format!("{root}{tail}");
    if !ctx.static_state.receivers.insert(dedup_key) {
        return Ok(suppress_fallback);
    }
    sink.charge_visits(statics.len())?;
    for imp in statics {
        let fqn = strip_static_import_prefix(imp);
        sink.insert(format!("call:{fqn}{tail}"))?;
    }
    Ok(suppress_fallback)
}

fn format_java_tail(segs_after_root: &[impl AsRef<str>], suffix: &str) -> String {
    let mut tail = String::new();
    for seg in segs_after_root {
        tail.push('.');
        tail.push_str(seg.as_ref());
    }
    tail.push_str(suffix);
    tail
}

fn java_chain_qual_mode(chain: &[String], allow_expr_only: bool) -> JavaQualMode {
    if java_chain_is_type_only(chain) {
        JavaQualMode::TypeOnly
    } else if allow_expr_only && chain.len() == 1 {
        JavaQualMode::ExprOnly
    } else {
        JavaQualMode::Ambiguous
    }
}

fn emit_java_multi_static_call_targets(
    ctx: &mut JavaEmitCtx<'_, '_>,
    node: Node<'_>,
    sink: &mut DepSink<'_>,
) -> Result<bool, ClaimLockError> {
    match node.kind() {
        "method_invocation" => {
            let (Some(obj), Some(name_n)) = (
                node.child_by_field_name("object"),
                node.child_by_field_name("name"),
            ) else {
                return Ok(false);
            };
            let name = node_text(name_n, ctx.src).trim();
            if name.is_empty() {
                return Ok(false);
            }
            let Some(chain) = flatten_dot_chain(obj, ctx.src) else {
                return Ok(false);
            };
            let has_super = java_has_super_child(node);
            let mode = if has_super {
                JavaQualMode::TypeOnly
            } else {
                java_chain_qual_mode(&chain, false)
            };
            let method_suffix = if has_super {
                format!(".super.{name}")
            } else {
                format!(".{name}")
            };
            let tail = format_java_tail(&chain[1..], &method_suffix);
            emit_multi_static_for_root(ctx, &chain[0], &tail, mode, sink)
        }
        "object_creation_expression" => {
            let Some(ty) = node.child_by_field_name("type") else {
                return Ok(false);
            };
            let Some((segs, dims)) =
                collect_java_type_segments(ty, ctx.src, MAX_DOT_CHAIN_SEGMENTS)
            else {
                return Ok(false);
            };
            if let Some(recv) = java_qualified_new_receiver(node) {
                if dims > 0 {
                    return Ok(false);
                }
                let Some(chain) = flatten_dot_chain(recv, ctx.src) else {
                    return Ok(false);
                };
                let mode = java_chain_qual_mode(&chain, true);
                let tail = format_java_tail(&chain[1..], &format!(".{}", segs.join(".")));
                return emit_multi_static_for_root(ctx, &chain[0], &tail, mode, sink);
            }
            let tail = format_java_tail(&segs[1..], &"[]".repeat(dims));
            emit_multi_static_for_root(ctx, segs[0], &tail, JavaQualMode::TypeOnly, sink)
        }
        "method_reference" => {
            let Some((lhs, rhs)) = split_java_method_reference(node) else {
                return Ok(false);
            };
            let rhs_text = node_text(rhs, ctx.src).trim();
            if rhs_text == "new" {
                let Some((segs, dims)) =
                    collect_java_type_segments(lhs, ctx.src, MAX_DOT_CHAIN_SEGMENTS)
                else {
                    return Ok(false);
                };
                let tail = format_java_tail(&segs[1..], &"[]".repeat(dims));
                emit_multi_static_for_root(ctx, segs[0], &tail, JavaQualMode::TypeOnly, sink)
            } else {
                let Some(chain) = flatten_dot_chain(lhs, ctx.src) else {
                    return Ok(false);
                };
                let mode = java_chain_qual_mode(&chain, false);
                let tail = format_java_tail(&chain[1..], &format!(".{rhs_text}"));
                emit_multi_static_for_root(ctx, &chain[0], &tail, mode, sink)
            }
        }
        _ => Ok(false),
    }
}

pub(super) fn emit_java_static_calls(
    ctx: &mut JavaEmitCtx<'_, '_>,
    node: Node<'_>,
    sink: &mut DepSink<'_>,
) -> Result<bool, ClaimLockError> {
    if emit_java_multi_static_call_targets(ctx, node, sink)? {
        return Ok(true);
    }
    if node.kind() != "method_invocation" || node.child_by_field_name("object").is_some() {
        return Ok(false);
    }
    let Some(name_node) = node.child_by_field_name("name") else {
        return Ok(false);
    };
    let name = node_text(name_node, ctx.src).trim();
    let Some(statics) = ctx.parsed.java_static_imports().get(name) else {
        return Ok(false);
    };
    if statics.is_empty() {
        return Ok(false);
    }
    // JLS §15.12.1: a method declared in an enclosing class or record shadows static imports.
    if ctx.java_scope.is_some_and(|scope| scope.has_method(name)) {
        if !is_builtin_noise_call(LanguageId::Java, name, ctx.symbol_index) {
            sink.insert(format!("call:{name}"))?;
        }
        return Ok(true);
    }
    if !ctx.static_state.calls.insert(name) {
        return Ok(true);
    }
    sink.charge_visits(statics.len())?;
    for imp in statics {
        let fqn = strip_static_import_prefix(imp);
        if !is_builtin_noise_call(LanguageId::Java, fqn, ctx.symbol_index) {
            sink.insert(format!("call:{fqn}"))?;
        }
    }
    Ok(true)
}

pub(super) fn emit_java_import_refs(
    ctx: &mut JavaEmitCtx<'_, '_>,
    node: Node<'_>,
    ancestors: Option<&[Node<'_>]>,
    is_unqualified_call_name: bool,
    sink: &mut DepSink<'_>,
) -> Result<(), ClaimLockError> {
    let root_name = node_text(node, ctx.src).trim();
    if root_name.is_empty() {
        return Ok(());
    }
    let type_imp = ctx.parsed.java_type_imports().get(root_name);
    let static_imps = ctx.parsed.java_static_imports().get(root_name);
    if type_imp.is_none() && static_imps.is_none() {
        return Ok(());
    }
    if node.kind() == "type_identifier" || is_java_type_only_ident(node, ancestors, ctx.src) {
        if node.kind() == "type_identifier" && root_name == "var" {
            return Ok(());
        }
        if ctx
            .java_scope
            .is_some_and(|scope| scope.has_type_or_type_param(root_name))
        {
            return Ok(());
        }
        if let Some(t) = type_imp {
            sink.insert(format!("import:{t}"))?;
        } else if let Some(statics) = static_imps
            && ctx.static_state.imports.insert(root_name)
        {
            sink.charge_visits(statics.len())?;
            for imp in statics {
                sink.insert(format!("import:{imp}"))?;
            }
        }
        return Ok(());
    }
    if is_unqualified_call_name {
        if ctx
            .java_scope
            .is_some_and(|scope| scope.has_method(root_name))
        {
            return Ok(());
        }
    } else {
        let shadowed_val = ctx
            .java_scope
            .is_some_and(|scope| scope.has_value(root_name));
        let shadowed_type = ctx
            .java_scope
            .is_some_and(|scope| scope.has_type_or_type_param(root_name));
        let (parent, _) = pop_parent(node, ancestors);
        let can_be_type_qual = is_java_type_or_ambiguous_qualifier(node, parent, ctx.src);
        if can_be_type_qual
            && !shadowed_val
            && !shadowed_type
            && let Some(t) = type_imp
        {
            sink.insert(format!("import:{t}"))?;
        }
        if shadowed_val {
            return Ok(());
        }
    }
    if let Some(statics) = static_imps
        && ctx.static_state.imports.insert(root_name)
    {
        sink.charge_visits(statics.len())?;
        for imp in statics {
            sink.insert(format!("import:{imp}"))?;
        }
    }
    Ok(())
}

fn is_java_type_or_ambiguous_qualifier(
    node: Node<'_>,
    parent: Option<Node<'_>>,
    src: &[u8],
) -> bool {
    let Some(parent) = parent else {
        return false;
    };
    let id = node.id();
    match parent.kind() {
        "method_invocation" => {
            parent
                .child_by_field_name("object")
                .is_some_and(|obj| obj.id() == id)
                || java_has_super_child(parent)
        }
        "field_access" => {
            parent
                .child_by_field_name("object")
                .is_some_and(|obj| obj.id() == id)
                || java_has_super_child(parent)
        }
        "method_reference" => split_java_method_reference(parent)
            .is_some_and(|(lhs, rhs)| lhs.id() == id || node_text(rhs, src).trim() == "new"),
        _ => false,
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/treesitter/java_calls.rs"]
mod tests;
