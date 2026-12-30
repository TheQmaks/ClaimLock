use std::collections::HashSet;
use std::sync::Arc;

use tree_sitter::Node;

use super::js_ts_decorators::is_ts_type_only_export_specifier;
use super::js_ts_members::{index_class_body, index_enum_body, index_interface_body};
use super::js_ts_rebindings::{
    JsModuleRebindCtx, JsRebinding, collect_js_assign_lhs, collect_js_class_load_rebindings,
    collect_js_enum_load_rebindings, collect_js_rebindings_with_ctx, first_non_comment_named_child,
    flush_js_rebindings, is_js_callable_value,
};
use super::js_ts_strings::decode_js_string_literal;
use super::js_ts_using::{
    collect_ts_using_assignments_with_await, ts_using_assign_inline_prefixes,
};
use super::{
    CachedSymbolIndex, CachedSymbolMatch, NodeLocator, SymbolScopeId, cache_nodes, empty_locators,
    node_text,
};

struct ExportMeta<'tree> {
    decs: Arc<[NodeLocator]>,
    keywords: Vec<Node<'tree>>,
    is_default: bool,
}

fn unwrap_export<'a, 'tree>(
    child: Node<'tree>,
    scope: SymbolScopeId,
    src: &'a [u8],
    module_ctx: &JsModuleRebindCtx<'a>,
    rebindings: &mut Vec<JsRebinding<'a, 'tree>>,
) -> Option<(Node<'tree>, ExportMeta<'tree>)> {
    let (mut decs, mut keywords) = (Vec::new(), Vec::new());
    let mut inner = if child.kind() == "export_statement" {
        let mut dcur = child.walk();
        for sub in child.children(&mut dcur) {
            match sub.kind() {
                "decorator" => decs.push(sub),
                "export" | "default" => keywords.push(sub),
                _ => {}
            }
        }
        child
            .child_by_field_name("declaration")
            .or_else(|| child.child_by_field_name("value"))?
    } else {
        child
    };
    let is_ambient = inner.kind() == "ambient_declaration";
    if is_ambient {
        let mut acur = inner.walk();
        keywords.extend(
            inner
                .children(&mut acur)
                .find(|s| !s.is_named() && s.kind() == "declare"),
        );
        inner = inner
            .child_by_field_name("declaration")
            .or_else(|| first_non_comment_named_child(inner))?;
    }
    if scope == SymbolScopeId::ROOT && !is_ambient {
        for &dec in &decs {
            collect_js_rebindings_with_ctx(dec, src, module_ctx, rebindings);
        }
    }
    let is_default = scope == SymbolScopeId::ROOT && keywords.iter().any(|k| k.kind() == "default");
    let decs = cache_nodes(&decs);
    Some((
        inner,
        ExportMeta {
            decs,
            keywords,
            is_default,
        },
    ))
}

struct FnGroup<'a, 'tree> {
    name: &'a str,
    prev_stmts: Vec<Node<'tree>>,
    last: (Node<'tree>, Node<'tree>, ExportMeta<'tree>),
}

fn prepend_stmts(stmts: &[Node<'_>], tail: Arc<[NodeLocator]>) -> Arc<[NodeLocator]> {
    if stmts.is_empty() {
        return tail;
    }
    stmts
        .iter()
        .copied()
        .map(NodeLocator::from_node)
        .chain(tail.iter().copied())
        .collect()
}

fn flush_fn_group<'a>(pending: &mut Option<FnGroup<'a, '_>>, state: &mut JsIndexState<'a, '_, '_>) {
    if let Some(group) = pending.take() {
        let (_, target, mut meta) = group.last;
        meta.decs = prepend_stmts(&group.prev_stmts, meta.decs);
        index_function(
            target,
            state.src,
            state.scope,
            meta,
            state.index,
            &mut state.default_live_bindings,
        );
    }
}

struct JsIndexState<'a, 'b, 'tree> {
    src: &'a [u8],
    scope: SymbolScopeId,
    index: &'b mut CachedSymbolIndex,
    module_ctx: &'b JsModuleRebindCtx<'a>,
    rebindings: Vec<JsRebinding<'a, 'tree>>,
    default_live_bindings: HashSet<&'a str>,
}

pub(super) fn index(
    parent: Node<'_>,
    src: &[u8],
    scope: SymbolScopeId,
    index: &mut CachedSymbolIndex,
) {
    let mut pending: Option<FnGroup<'_, '_>> = None;
    let module_ctx = if scope == SymbolScopeId::ROOT {
        JsModuleRebindCtx::from_program(parent, src)
    } else {
        JsModuleRebindCtx::default()
    };
    let mut state = JsIndexState {
        src,
        scope,
        index,
        module_ctx: &module_ctx,
        rebindings: Vec::new(),
        default_live_bindings: HashSet::new(),
    };
    let mut cursor = parent.walk();
    for child in parent.children(&mut cursor) {
        if child.kind() != "comment" && child.is_named() {
            index_child(child, &mut pending, &mut state);
        }
    }
    flush_fn_group(&mut pending, &mut state);
    flush_js_rebindings(
        state.scope,
        state.index,
        &state.default_live_bindings,
        state.rebindings,
    );
}

fn index_child<'a, 'tree>(
    child: Node<'tree>,
    pending: &mut Option<FnGroup<'a, 'tree>>,
    state: &mut JsIndexState<'a, '_, 'tree>,
) {
    let Some((target, mut meta)) = unwrap_export(
        child,
        state.scope,
        state.src,
        state.module_ctx,
        &mut state.rebindings,
    ) else {
        flush_fn_group(pending, state);
        if state.scope == SymbolScopeId::ROOT && child.kind() == "export_statement" {
            index_export_clause(
                child,
                state.src,
                state.index,
                &mut state.default_live_bindings,
            );
        }
        return;
    };
    if target.kind() == "function_signature" {
        let Some(name) = target
            .child_by_field_name("name")
            .map(|n| node_text(n, state.src))
            .filter(|s| !s.is_empty())
        else {
            flush_fn_group(pending, state);
            return;
        };
        if pending.as_ref().is_some_and(|g| g.name != name) {
            flush_fn_group(pending, state);
        }
        if let Some(g) = pending.as_mut() {
            g.prev_stmts.push(g.last.0);
            meta.is_default |= g.last.2.is_default;
            g.last = (child, target, meta);
        } else {
            *pending = Some(FnGroup {
                name,
                prev_stmts: Vec::new(),
                last: (child, target, meta),
            });
        }
        return;
    }
    let is_fn_impl = matches!(
        target.kind(),
        "function_declaration" | "generator_function_declaration"
    );
    if is_fn_impl
        && let Some(mut g) = pending.take_if(|g| {
            target
                .child_by_field_name("name")
                .is_some_and(|n| g.name == node_text(n, state.src))
        })
    {
        g.prev_stmts.push(g.last.0);
        meta.decs = prepend_stmts(&g.prev_stmts, meta.decs);
        meta.is_default |= g.last.2.is_default;
    } else {
        flush_fn_group(pending, state);
    }
    index_target(target, meta, state);
}

fn index_target<'tree>(
    target: Node<'tree>,
    meta: ExportMeta<'tree>,
    state: &mut JsIndexState<'_, '_, 'tree>,
) {
    match target.kind() {
        "import_statement" | "ambient_declaration" | "module" | "internal_module" => {}
        "function_declaration"
        | "generator_function_declaration"
        | "function_expression"
        | "generator_function"
        | "arrow_function" => {
            index_function(
                target,
                state.src,
                state.scope,
                meta,
                state.index,
                &mut state.default_live_bindings,
            );
        }
        "class_declaration"
        | "abstract_class_declaration"
        | "class"
        | "interface_declaration"
        | "enum_declaration" => {
            index_container(target, meta, state);
        }
        "type_alias_declaration" => {
            if let Some(name) = target.child_by_field_name("name") {
                let m = CachedSymbolMatch::with_cached_prefixes(
                    target,
                    meta.decs,
                    cache_nodes(&meta.keywords),
                    target.child_by_field_name("value"),
                );
                state.index.push(state.scope, node_text(name, state.src), m);
            }
        }
        "lexical_declaration" | "variable_declaration" | "using_declaration" => {
            index_var_decl(target, &meta, state);
        }
        "expression_statement" => {
            index_expr_stmt(target, &meta, state);
        }
        _ if meta.is_default => {
            let val_node = (!is_js_callable_value(target)).then_some(target);
            let m = CachedSymbolMatch::with_cached_prefixes(
                target,
                meta.decs,
                cache_nodes(&meta.keywords),
                val_node,
            );
            state.index.push(SymbolScopeId::ROOT, "default", m);
            collect_js_rebindings_with_ctx(
                target,
                state.src,
                state.module_ctx,
                &mut state.rebindings,
            );
        }
        _ => collect_js_rebindings_with_ctx(
            target,
            state.src,
            state.module_ctx,
            &mut state.rebindings,
        ),
    }
}

fn index_function<'a>(
    target: Node<'_>,
    src: &'a [u8],
    scope: SymbolScopeId,
    meta: ExportMeta<'_>,
    index: &mut CachedSymbolIndex,
    default_live_bindings: &mut HashSet<&'a str>,
) {
    let inline = cache_nodes(&meta.keywords);
    let name_opt = target
        .child_by_field_name("name")
        .map(|n| node_text(n, src))
        .filter(|s| !s.is_empty());
    if let Some(name) = name_opt {
        index.push(
            scope,
            name,
            CachedSymbolMatch::with_cached_prefixes(
                target,
                Arc::clone(&meta.decs),
                Arc::clone(&inline),
                None,
            ),
        );
    }
    if meta.is_default {
        if let Some(name) = name_opt
            && matches!(
                target.kind(),
                "function_declaration" | "generator_function_declaration"
            )
        {
            default_live_bindings.insert(name);
        }
        index.push(
            SymbolScopeId::ROOT,
            "default",
            CachedSymbolMatch::with_cached_prefixes(target, meta.decs, inline, None),
        );
    }
}

fn decoded_export_name(node: Node<'_>, src: &[u8]) -> Option<String> {
    let decoded = decode_js_string_literal(node_text(node, src));
    (!decoded.is_empty()).then_some(decoded)
}

fn namespace_export_name(ns: Node<'_>, src: &[u8]) -> Option<String> {
    let mut cur = ns.walk();
    ns.children(&mut cur)
        .filter(|c| c.kind() != "comment")
        .last()
        .and_then(|c| decoded_export_name(c, src))
}

fn index_export_clause<'a>(
    export_stmt: Node<'_>,
    src: &'a [u8],
    index: &mut CachedSymbolIndex,
    default_live_bindings: &mut HashSet<&'a str>,
) {
    let has_source = export_stmt.child_by_field_name("source").is_some();
    let mut inline_prefixes = Vec::new();
    let mut pcur = export_stmt.walk();
    for sub in export_stmt.children(&mut pcur) {
        if matches!(sub.kind(), "export" | "type") {
            inline_prefixes.push(sub);
        }
    }
    let shared_inline = cache_nodes(&inline_prefixes);
    let mut cur = export_stmt.walk();
    for sub in export_stmt.children(&mut cur) {
        if sub.kind() == "namespace_export"
            && has_source
            && let Some(exported) = namespace_export_name(sub, src)
        {
            let m = CachedSymbolMatch::with_cached_prefixes(
                sub,
                empty_locators(),
                Arc::clone(&shared_inline),
                None,
            );
            index.push(SymbolScopeId::ROOT, &exported, m);
            continue;
        }
        if sub.kind() != "export_clause" {
            continue;
        }
        let mut sc = sub.walk();
        for spec in sub
            .children(&mut sc)
            .filter(|s| s.kind() == "export_specifier")
        {
            let alias = spec
                .child_by_field_name("alias")
                .and_then(|a| decoded_export_name(a, src));
            let name = spec
                .child_by_field_name("name")
                .and_then(|n| decoded_export_name(n, src));
            let exported = if has_source {
                alias.or(name)
            } else {
                alias.filter(|a| a == "default" || name.as_deref() != Some(a.as_str()))
            };
            let Some(exported) = exported else {
                continue;
            };
            if !has_source
                && exported == "default"
                && !is_ts_type_only_export_specifier(spec)
                && let Some(orig) = spec.child_by_field_name("name")
                && orig.kind() == "identifier"
            {
                let orig_name = node_text(orig, src).trim();
                if !orig_name.is_empty() {
                    default_live_bindings.insert(orig_name);
                }
            }
            let m = CachedSymbolMatch::with_cached_prefixes(
                spec,
                empty_locators(),
                Arc::clone(&shared_inline),
                None,
            );
            index.push(SymbolScopeId::ROOT, &exported, m);
        }
    }
}

fn index_container<'tree>(
    target: Node<'tree>,
    meta: ExportMeta<'tree>,
    state: &mut JsIndexState<'_, '_, 'tree>,
) {
    let inline = cache_nodes(&meta.keywords);
    let name_opt = target
        .child_by_field_name("name")
        .map(|name_node| node_text(name_node, state.src))
        .filter(|name| !name.is_empty());
    let mut container_scope = None;
    if let Some(name) = name_opt {
        let sym_scope = state.index.enter(state.scope, name);
        let m = CachedSymbolMatch::with_cached_prefixes(
            target,
            Arc::clone(&meta.decs),
            Arc::clone(&inline),
            None,
        );
        state.index.push_at(sym_scope, m);
        container_scope = Some(sym_scope);
    }
    if meta.is_default {
        if let Some(name) = name_opt
            && matches!(
                target.kind(),
                "class_declaration" | "abstract_class_declaration"
            )
        {
            state.default_live_bindings.insert(name);
        }
        let default_scope = state.index.enter(SymbolScopeId::ROOT, "default");
        state.index.push_at(
            default_scope,
            CachedSymbolMatch::with_cached_prefixes(target, meta.decs, inline, None),
        );
        if container_scope.is_none() {
            container_scope = Some(default_scope);
        }
    }
    let Some(nested_scope) = container_scope else {
        return;
    };
    let Some(body) = target.child_by_field_name("body") else {
        return;
    };
    match target.kind() {
        "interface_declaration" => {
            index_interface_body(body, state.src, nested_scope, state.index);
        }
        "enum_declaration" => {
            index_enum_body(body, state.src, nested_scope, state.index);
            if state.scope == SymbolScopeId::ROOT {
                collect_js_enum_load_rebindings(
                    body,
                    state.src,
                    state.module_ctx,
                    &mut state.rebindings,
                );
            }
        }
        _ => {
            index_class_body(
                body,
                state.src,
                nested_scope,
                state.index,
                is_js_callable_value,
            );
            if state.scope == SymbolScopeId::ROOT {
                collect_js_class_load_rebindings(
                    target,
                    state.src,
                    state.module_ctx,
                    &mut state.rebindings,
                );
            }
        }
    }
}

fn push_var_like_binding<'tree>(
    owner: Node<'tree>,
    name_node: Node<'tree>,
    val_node: Option<Node<'tree>>,
    decs: &Arc<[NodeLocator]>,
    inline: &Arc<[NodeLocator]>,
    state: &mut JsIndexState<'_, '_, 'tree>,
) {
    if name_node.kind() == "identifier" {
        let is_fn = val_node.is_some_and(is_js_callable_value);
        state.index.push(
            state.scope,
            node_text(name_node, state.src),
            CachedSymbolMatch::with_cached_prefixes(
                owner,
                Arc::clone(decs),
                Arc::clone(inline),
                if is_fn { None } else { val_node },
            ),
        );
    } else {
        collect_js_assign_lhs(
            name_node,
            state.src,
            owner,
            state.module_ctx,
            &mut state.rebindings,
        );
    }
}

fn index_var_decl<'tree>(
    target: Node<'tree>,
    meta: &ExportMeta<'tree>,
    state: &mut JsIndexState<'_, '_, 'tree>,
) {
    let mut inline_prefixes = meta.keywords.clone();
    let mut kcur = target.walk();
    let kinds: Vec<_> = target.children_by_field_name("kind", &mut kcur).collect();
    if kinds.is_empty() {
        let mut cur = target.walk();
        inline_prefixes.extend(
            target
                .children(&mut cur)
                .find(|c| matches!(c.kind(), "const" | "let" | "var" | "using")),
        );
    } else {
        inline_prefixes.extend(kinds);
    }
    let shared_inline = cache_nodes(&inline_prefixes);

    let mut vcur = target.walk();
    for decl in target.children(&mut vcur) {
        if decl.kind() != "variable_declarator" {
            continue;
        }
        let val_node = decl.child_by_field_name("value");
        if let Some(name_node) = decl.child_by_field_name("name") {
            push_var_like_binding(decl, name_node, val_node, &meta.decs, &shared_inline, state);
        }
        if let Some(val) = val_node {
            collect_js_rebindings_with_ctx(val, state.src, state.module_ctx, &mut state.rebindings);
        }
    }
}

fn index_expr_stmt<'tree>(
    target: Node<'tree>,
    meta: &ExportMeta<'tree>,
    state: &mut JsIndexState<'_, '_, 'tree>,
) {
    let assigns = collect_ts_using_assignments_with_await(target);
    if assigns.is_empty() {
        collect_js_rebindings_with_ctx(target, state.src, state.module_ctx, &mut state.rebindings);
        return;
    }
    let first_assign = assigns[0].assign;
    let first_await = assigns[0].await_expr;
    for entry in assigns {
        let mut inline_prefixes = meta.keywords.clone();
        inline_prefixes.extend(ts_using_assign_inline_prefixes(
            entry.assign,
            entry.await_expr,
            first_await,
            first_assign,
        ));
        let shared_inline = cache_nodes(&inline_prefixes);
        let val_node = entry.assign.child_by_field_name("right");
        if let Some(left) = entry.assign.child_by_field_name("left") {
            push_var_like_binding(
                entry.assign,
                left,
                val_node,
                &meta.decs,
                &shared_inline,
                state,
            );
        }
        if let Some(val) = val_node {
            collect_js_rebindings_with_ctx(val, state.src, state.module_ctx, &mut state.rebindings);
        }
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/languages/js_ts.rs"]
mod tests;
