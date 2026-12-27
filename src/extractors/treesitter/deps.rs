use std::collections::BTreeSet;
use std::sync::Arc;

use tree_sitter::Node;

use crate::errors::ClaimLockError;
use crate::extractors::languages::{CachedSymbolIndex, LanguageId, MAX_AST_DEPTH, SymbolMatch};

use super::callees::{extract_call_target, extract_rust_call_targets};
use super::dep_positions::{
    is_non_import_ident_pos_with_ancestors, is_reference_ident_with_ancestors,
};
pub(super) use super::deps_budget::{
    DepAccum, DepAncestorState, DepScopes, DepSink, DepWalkEvent, EnclosingDepsScopeKey,
    SubtreeDepsKey, ast_depth_error, compute_enclosing_deps_scope_key, emit_active_wildcards,
    has_active_wildcards,
};
use super::import_lookup::{ImportLookup, resolve_import_reference_with_ancestors};
use super::java_calls::{
    JavaEmitCtx, JavaStaticEmitState, emit_java_import_refs, emit_java_static_calls,
};
use super::java_enclosing::{
    JavaChildPushCtx, JavaEnclosingScope, bind_java_local_range, bind_java_pattern_from_cache,
    enter_java_scope_event, push_java_dep_children,
};
use super::java_patterns::JavaPatternCache;
use super::java_wildcards::retain_java_wildcard_imports;
use super::local_scopes::{build_local_enclosing_scopes, try_enter_local_scope};
use super::local_scopes_js::{
    emit_js_multi_ident_deps_with_ancestors, emit_js_node_deps_with_ancestors, emit_js_reexport_dep,
};
use super::local_scopes_py_class::apply_local_scope_event;
use super::noise::{
    is_builtin_noise_call_in_scope, is_unresolved_non_rust_wildcard_ident,
    is_unresolved_unqualified_call_in_env,
};
use super::py_cond_emit::{emit_py_cond_call_targets, emit_py_cond_import_refs};
use super::rust_attrs::{RustAttrCtx, handle_rust_attr_or_token_node};
use super::rust_local_shadows::{
    RustLocalShadows, RustNs, RustShadowMark, cached_rust_container_scan, enter_rust_shadow_scope,
    push_rust_dep_children, visit_rust_dep_ident,
};
use super::rust_scopes::{
    RustModScopes, build_rust_enclosing_scopes, emit_rust_relative_scoped_refs,
    enter_rust_scope_node,
};
use super::{
    AstVisitCharger, ExtractionBudget, ParsedSource, is_js_ts_language, js_export_specifier_source,
};

pub(super) fn extract_symbol_deps(
    parsed: &ParsedSource,
    sym: &SymbolMatch<'_>,
    target_label: &str,
    budget: &mut ExtractionBudget,
) -> Result<BTreeSet<String>, ClaimLockError> {
    let lang_id = parsed.lang_id();
    let src = parsed.source_bytes();
    let mut deps = BTreeSet::new();
    let mut rust_scopes = (lang_id == LanguageId::Rust)
        .then(|| build_rust_enclosing_scopes(parsed, sym.node, target_label, budget))
        .transpose()?;
    let mut rust_shadows = rust_scopes
        .as_ref()
        .map(|rs| RustLocalShadows::build(parsed, sym.node, rs.depth(), target_label))
        .transpose()?;
    let mut local_scopes = build_local_enclosing_scopes(parsed, sym.node, target_label, budget)?;
    let mut java_scope = (lang_id == LanguageId::Java)
        .then(|| JavaEnclosingScope::build(parsed, sym.node, target_label))
        .transpose()?;
    let mut scopes = DepScopes {
        rust: rust_scopes.as_mut(),
        rust_shadows: rust_shadows.as_mut(),
        local: &mut local_scopes,
        java: java_scope.as_mut(),
    };
    let scope_cache_key = compute_enclosing_deps_scope_key(lang_id, sym.node, &scopes);
    let mut acc = DepAccum::new(parsed, target_label, budget, &mut deps);
    let sym_parent_id = sym.node.parent().map(|n| n.id());
    for &prefix in &sym.prefix_nodes {
        scopes.with_prefix_scope(
            parsed,
            prefix,
            sym_parent_id,
            target_label,
            scope_cache_key,
            |s, k| extract_subtree_deps_with_scope_cache(&mut acc, s, prefix, k),
        )??;
    }
    if is_js_ts_language(lang_id)
        && let Some(source) = js_export_specifier_source(sym.node)
    {
        acc.sink()
            .capture(|tmp| emit_js_reexport_dep(sym.node, source, src, tmp))?;
    } else {
        collect_deps_in_scope(&mut acc, &mut scopes, &[sym.node])?;
        collect_inherited_symbol_deps(&mut acc, &mut scopes, sym, scope_cache_key)?;
    }
    if lang_id == LanguageId::Java && !parsed.java_wildcards().is_empty() {
        let mut tmp = BTreeSet::new();
        retain_java_wildcard_imports(parsed, sym, target_label, acc.budget, &mut tmp)?;
        acc.sink().extend_from_temp(tmp)?;
    }
    Ok(deps)
}

fn collect_inherited_symbol_deps(
    acc: &mut DepAccum<'_>,
    scopes: &mut DepScopes<'_, '_>,
    sym: &SymbolMatch<'_>,
    scope_cache_key: Option<EnclosingDepsScopeKey>,
) -> Result<(), ClaimLockError> {
    let mut extras = [None, None];
    if acc.parsed.lang_id() == LanguageId::Go && sym.node.kind() == "const_spec" {
        if sym.node.child_by_field_name("type").is_none() {
            extras[0] = sym.go_type_node;
        }
        if sym.node.child_by_field_name("value").is_none() {
            extras[1] = sym.value_node;
        }
    } else if is_js_ts_language(acc.parsed.lang_id()) {
        extras[0] = sym.ts_enum_base_node;
    }
    for node in extras.into_iter().flatten() {
        extract_subtree_deps_with_scope_cache(acc, scopes, node, scope_cache_key)?;
    }
    Ok(())
}

fn extract_subtree_deps_with_scope_cache(
    acc: &mut DepAccum<'_>,
    scopes: &mut DepScopes<'_, '_>,
    node: Node<'_>,
    scope_cache_key: Option<EnclosingDepsScopeKey>,
) -> Result<(), ClaimLockError> {
    let Some(scope_key) = scope_cache_key else {
        return collect_deps_in_scope(acc, scopes, &[node]);
    };
    let key = SubtreeDepsKey {
        node_id: node.id(),
        scope_key,
    };
    if let Some(hit) = acc.parsed.get_subtree_deps(key) {
        acc.budget.charge_visits(hit.len(), acc.target_label)?;
        let hit_bytes: usize = hit.iter().fold(0usize, |sum, s| {
            sum.saturating_add(s.len().saturating_add(1))
        });
        acc.budget.charge_bytes(hit_bytes, acc.target_label)?;
        acc.deps.extend(hit.iter().cloned());
        return Ok(());
    }
    let saved_rust_globs = scopes
        .rust
        .as_deref()
        .map(RustModScopes::save_and_reset_globs_emitted);
    let saved_local_wc: Vec<bool> = scopes
        .local
        .iter_mut()
        .map(|f| std::mem::replace(&mut f.wildcards_emitted, false))
        .collect();
    let mut sub_deps = BTreeSet::new();
    let res = {
        let mut sub_acc = DepAccum::new(acc.parsed, acc.target_label, acc.budget, &mut sub_deps);
        collect_deps_in_scope(&mut sub_acc, scopes, &[node])
    };
    if let (Some(rs), Some(saved)) = (scopes.rust.as_deref(), saved_rust_globs.as_deref()) {
        rs.restore_globs_emitted(saved);
    }
    for (f, flag) in scopes.local.iter_mut().zip(saved_local_wc) {
        f.wildcards_emitted = flag;
    }
    res?;
    let arc = Arc::new(sub_deps);
    acc.parsed.insert_subtree_deps(key, Arc::clone(&arc));
    acc.deps.extend(arc.iter().cloned());
    Ok(())
}

fn try_enter_nested_scope_tracked<'tree>(
    acc: &mut DepAccum<'_>,
    scopes: &mut DepScopes<'_, '_>,
    ancestors: &mut DepAncestorState<'tree>,
    node: Node<'tree>,
    depth: usize,
    stack: &mut Vec<DepWalkEvent<'tree>>,
) -> Result<bool, ClaimLockError> {
    let anc_mark = ancestors.enter_speculative(stack);
    let entered = try_enter_nested_scope(acc, scopes, node, depth, ancestors.parent(), stack)?;
    Ok(ancestors.finish_speculative(node, entered, anc_mark, stack))
}

fn try_enter_nested_scope<'tree>(
    acc: &mut DepAccum<'_>,
    scopes: &mut DepScopes<'_, '_>,
    node: Node<'tree>,
    depth: usize,
    parent: Option<Node<'tree>>,
    stack: &mut Vec<DepWalkEvent<'tree>>,
) -> Result<bool, ClaimLockError> {
    if acc.parsed.lang_id() == LanguageId::Rust
        && let Some(rust_scopes) = scopes.rust.as_deref_mut()
    {
        let scope_body = if node.kind() == "mod_item" {
            node.child_by_field_name("body").map(|b| (b, true))
        } else if node.kind() == "block"
            && cached_rust_container_scan(acc.parsed, node).has_scope_decls
        {
            Some((node, false))
        } else {
            None
        };
        if let Some((body, is_mod)) = scope_body {
            enter_rust_scope_node(acc, rust_scopes, body, is_mod, depth, stack)?;
            return Ok(true);
        }
    }
    try_enter_local_scope(acc, scopes.local, node, depth, parent, stack)
}

fn next_dep_walk_node<'tree, 'src>(
    event: DepWalkEvent<'tree>,
    scopes: &mut DepScopes<'_, '_>,
    java_pat_cache: &mut JavaPatternCache<'src>,
    ancestors: &mut DepAncestorState<'tree>,
    acc: &mut DepAccum<'src>,
) -> Result<Option<(Node<'tree>, usize, bool)>, ClaimLockError> {
    let out = match event {
        ev @ (DepWalkEvent::PushAncestor(_) | DepWalkEvent::PopAncestor) => {
            ancestors.apply_event(&ev);
            None
        }
        DepWalkEvent::PopRustMod => {
            if let Some(rs) = scopes.rust.as_deref_mut() {
                rs.pop_mod();
            }
            None
        }
        DepWalkEvent::PopRustShadow(mark) => {
            if let Some(s) = scopes.rust_shadows.as_deref_mut() {
                s.pop(mark);
            }
            None
        }
        DepWalkEvent::ApplyRustValueShadow(names, depth) => {
            if let Some(s) = scopes.rust_shadows.as_deref_mut() {
                s.push_values(&names, depth);
            }
            None
        }
        DepWalkEvent::ApplyRustMacroShadow(name, depth) => {
            if let Some(s) = scopes.rust_shadows.as_deref_mut() {
                s.push_macro(&name, depth);
            }
            None
        }
        ev @ (DepWalkEvent::PopLocalScope
        | DepWalkEvent::PushLocalFrame(_)
        | DepWalkEvent::ApplyLocalShadow(_)
        | DepWalkEvent::ApplyPythonClassShadow(_)
        | DepWalkEvent::ApplyPythonClassDel(_)
        | DepWalkEvent::ClearPythonClassOverlays(_)
        | DepWalkEvent::SetPythonClassCond(_)) => {
            apply_local_scope_event(scopes.local, &mut acc.py_cond, ev);
            None
        }
        DepWalkEvent::PopJavaScope(mark) => {
            if let Some(j) = scopes.java.as_deref_mut() {
                j.pop(mark);
            }
            None
        }
        DepWalkEvent::BindJavaPattern(expr_id, when_true) => {
            if let Some(j) = scopes.java.as_deref_mut() {
                bind_java_pattern_from_cache(
                    java_pat_cache,
                    expr_id,
                    when_true,
                    j,
                    acc.budget,
                    acc.target_label,
                )?;
            }
            None
        }
        DepWalkEvent::BindJavaLocalRange(s, e) => {
            if let Some(j) = scopes.java.as_deref_mut() {
                bind_java_local_range(acc.parsed.source_bytes(), s, e, j);
            }
            None
        }
        DepWalkEvent::Enter(n, d) => Some((n, d, false)),
        DepWalkEvent::EnterJavaCallName(n, d) => Some((n, d, true)),
    };
    Ok(out)
}

fn collect_deps_in_scope(
    acc: &mut DepAccum<'_>,
    scopes: &mut DepScopes<'_, '_>,
    roots: &[Node<'_>],
) -> Result<(), ClaimLockError> {
    let lang_id = acc.parsed.lang_id();
    let src = acc.parsed.source_bytes();
    let file_wildcards = acc.parsed.wildcard_imports();
    let mut java_pat_cache = JavaPatternCache::new();
    let mut java_static_state = JavaStaticEmitState::default();
    let mut file_wildcards_emitted = false;
    let mut ancestors = DepAncestorState::new(roots);
    let mut stack: Vec<_> = roots
        .iter()
        .copied()
        .map(|n| DepWalkEvent::Enter(n, 0))
        .collect();
    while let Some(event) = stack.pop() {
        let Some((node, depth, is_java_unqual_call_name)) =
            next_dep_walk_node(event, scopes, &mut java_pat_cache, &mut ancestors, acc)?
        else {
            continue;
        };
        if depth > MAX_AST_DEPTH {
            return Err(ast_depth_error(acc.target_label));
        }
        AstVisitCharger::new(Some(acc.budget), acc.target_label).tick()?;
        let rust_if_pop = (lang_id == LanguageId::Rust).then_some(()).and_then(|()| {
            let (rs, sh) = (scopes.rust.as_deref()?, scopes.rust_shadows.as_deref_mut()?);
            enter_rust_shadow_scope(node, ancestors.parent(), src, rs, sh, &mut stack)
        });
        if try_enter_nested_scope_tracked(acc, scopes, &mut ancestors, node, depth, &mut stack)? {
            continue;
        }
        let check_wildcards = has_active_wildcards(file_wildcards, file_wildcards_emitted, scopes);
        let em = &mut file_wildcards_emitted;
        if lang_id == LanguageId::Rust
            && try_handle_rust_attr_step(
                acc,
                scopes,
                &mut ancestors,
                (node, depth, check_wildcards),
                (file_wildcards, &mut *em),
                &mut stack,
            )?
        {
            continue;
        }
        let java_prev = (lang_id == LanguageId::Java).then(|| {
            enter_java_scope_event(
                acc.parsed,
                node,
                ancestors.slice(),
                scopes.java.as_deref_mut(),
                &mut stack,
            )
        });
        let mut env = make_dep_node_env(
            acc.parsed,
            scopes,
            &mut java_static_state,
            ancestors.slice(),
            check_wildcards,
            is_java_unqual_call_name,
        );
        if visit_dep_node(&mut env, node, &mut acc.sink())? {
            emit_active_wildcards(scopes, file_wildcards, em, &mut acc.sink())?;
        }
        if let Some(rs) = scopes.rust.as_deref() {
            rs.sync_budget_and_limits(acc.budget, acc.target_label)?;
        }
        ancestors.push_children_scope(node, &mut stack);
        push_dep_children(
            acc,
            (node, depth),
            scopes,
            rust_if_pop,
            java_prev,
            &mut java_pat_cache,
            &mut stack,
        )?;
    }
    Ok(())
}

fn try_handle_rust_attr_step<'tree>(
    acc: &mut DepAccum<'_>,
    scopes: &mut DepScopes<'_, '_>,
    ancestors: &mut DepAncestorState<'tree>,
    (node, depth, check_wildcards): (Node<'tree>, usize, bool),
    (file_wildcards, file_wildcards_emitted): (&[String], &mut bool),
    stack: &mut Vec<DepWalkEvent<'tree>>,
) -> Result<bool, ClaimLockError> {
    if !matches!(node.kind(), "attribute" | "token_tree") {
        return Ok(false);
    }
    let Some(rs) = scopes.rust.as_deref() else {
        return Ok(false);
    };
    let anc_mark = ancestors.enter_speculative(stack);
    let ctx = RustAttrCtx {
        src: acc.parsed.source_bytes(),
        scopes: rs,
        rust_shadows: scopes.rust_shadows.as_deref(),
        check_wildcards,
    };
    let Some(saw) = handle_rust_attr_or_token_node(ctx, node, depth, &mut acc.sink(), stack)?
    else {
        return Ok(ancestors.finish_speculative(node, false, anc_mark, stack));
    };
    if saw {
        emit_active_wildcards(
            scopes,
            file_wildcards,
            file_wildcards_emitted,
            &mut acc.sink(),
        )?;
    }
    if let Some(rs) = scopes.rust.as_deref() {
        rs.sync_budget_and_limits(acc.budget, acc.target_label)?;
    }
    Ok(ancestors.finish_speculative(node, true, anc_mark, stack))
}

fn push_dep_children<'tree, 'src>(
    acc: &mut DepAccum<'src>,
    (node, depth): (Node<'tree>, usize),
    scopes: &DepScopes<'_, '_>,
    rust_if_pop: Option<RustShadowMark>,
    java_prev: Option<(usize, usize)>,
    java_pat_cache: &mut JavaPatternCache<'src>,
    stack: &mut Vec<DepWalkEvent<'tree>>,
) -> Result<(), ClaimLockError> {
    if acc.parsed.lang_id() == LanguageId::Rust
        && let Some(rs) = scopes.rust.as_deref()
    {
        push_rust_dep_children(
            node,
            depth,
            acc.parsed.source_bytes(),
            rs,
            rust_if_pop,
            stack,
        );
    } else if let Some((prev_local_len, prev_pat_len)) = java_prev {
        let mut j = JavaChildPushCtx {
            src: acc.parsed.source_bytes(),
            kw: acc.parsed.java_keyword_offsets(),
            prev_local_len,
            prev_pat_len,
            pat_cache: java_pat_cache,
            budget: acc.budget,
            target_label: acc.target_label,
        };
        push_java_dep_children(&mut j, node, depth, stack)?;
    } else {
        let start = stack.len();
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            stack.push(DepWalkEvent::Enter(child, depth + 1));
        }
        stack[start..].reverse();
    }
    Ok(())
}

fn make_dep_node_env<'a, 'src>(
    parsed: &'src ParsedSource,
    scopes: &'a DepScopes<'_, '_>,
    java_static_state: &'a mut JavaStaticEmitState<'src>,
    js_ancestors: Option<&'a [Node<'src>]>,
    check_wildcards: bool,
    is_java_unqual_call_name: bool,
) -> DepNodeEnv<'a, 'src>
where
    'src: 'a,
{
    let base = parsed.import_lookup();
    let active_imports = match scopes.rust.as_deref() {
        Some(rs) => base
            .with_rust_scopes(rs)
            .with_rust_shadows(scopes.rust_shadows.as_deref()),
        None => base
            .with_local_scopes(scopes.local)
            .with_java_scope(scopes.java.as_deref()),
    };
    DepNodeEnv {
        parsed,
        src: parsed.source_bytes(),
        symbol_index: parsed.symbol_index(),
        active_imports,
        rust_scopes: scopes.rust.as_deref(),
        rust_shadows: scopes.rust_shadows.as_deref(),
        java_scope: scopes.java.as_deref(),
        java_static_state,
        js_ancestors,
        check_wildcards,
        is_java_unqual_call_name,
    }
}

struct DepNodeEnv<'a, 'src> {
    parsed: &'a ParsedSource,
    src: &'src [u8],
    symbol_index: &'a CachedSymbolIndex,
    active_imports: ImportLookup<'a>,
    rust_scopes: Option<&'a RustModScopes<'a>>,
    rust_shadows: Option<&'a RustLocalShadows>,
    java_scope: Option<&'a JavaEnclosingScope>,
    java_static_state: &'a mut JavaStaticEmitState<'src>,
    js_ancestors: Option<&'a [Node<'src>]>,
    check_wildcards: bool,
    is_java_unqual_call_name: bool,
}

impl DepNodeEnv<'_, '_> {
    fn has_local_item(&self, name: &str, ns: RustNs) -> bool {
        match self.rust_scopes {
            Some(scopes) => scopes.has_local_item(name, ns),
            None => self.symbol_index.contains_key(name),
        }
    }
}

fn java_emit_ctx<'a, 'src>(env: &'a mut DepNodeEnv<'_, 'src>) -> JavaEmitCtx<'a, 'src> {
    JavaEmitCtx {
        parsed: env.parsed,
        src: env.src,
        symbol_index: env.symbol_index,
        java_scope: env.java_scope,
        static_state: env.java_static_state,
    }
}

fn visit_dep_node(
    env: &mut DepNodeEnv<'_, '_>,
    node: Node<'_>,
    sink: &mut DepSink<'_>,
) -> Result<bool, ClaimLockError> {
    let lang_id = env.parsed.lang_id();
    let mut saw_unresolved = false;
    let handled_java_call =
        lang_id == LanguageId::Java && emit_java_static_calls(&mut java_emit_ctx(env), node, sink)?;
    let mut call_targets = if lang_id == LanguageId::Rust {
        extract_rust_call_targets(node, env.src, env.active_imports)
    } else if !handled_java_call {
        extract_call_target(lang_id, node, env.src, env.active_imports)
            .into_iter()
            .collect()
    } else {
        Vec::new()
    };
    if lang_id == LanguageId::Python && env.active_imports.has_py_cond_imports() {
        let cond_unres = emit_py_cond_call_targets(
            node,
            env.src,
            env.active_imports,
            env.symbol_index,
            env.check_wildcards,
            &mut call_targets,
            sink,
        )?;
        saw_unresolved |= env.check_wildcards && cond_unres;
    }
    for call_name in call_targets {
        let (bare, ns) = match call_name.strip_suffix('!') {
            Some(b) => (b, RustNs::Macro),
            None => (call_name.as_str(), RustNs::Value),
        };
        let is_noise = is_builtin_noise_call_in_scope(lang_id, &call_name, false)
            && (call_name.contains('.')
                || call_name.contains("::")
                || !(env.has_local_item(bare, ns)
                    || env.active_imports.is_shadowed(bare)
                    || env.active_imports.is_rust_ns_shadowed(bare, ns)));
        if !is_noise {
            saw_unresolved |= env.check_wildcards
                && is_unresolved_unqualified_call_in_env(
                    lang_id,
                    &call_name,
                    env.rust_scopes.is_some(),
                    env.active_imports,
                    env.has_local_item(bare, ns),
                );
            sink.insert(format!("call:{call_name}"))?;
        }
    }
    if is_js_ts_language(lang_id) {
        emit_js_node_deps_with_ancestors(
            env.parsed,
            node,
            env.js_ancestors,
            env.src,
            env.active_imports,
            sink,
        )?;
    }
    if let Some(scopes) = env.rust_scopes {
        emit_rust_relative_scoped_refs(
            node,
            env.js_ancestors,
            env.src,
            scopes,
            env.rust_shadows,
            sink,
        )?;
    }
    if visit_dep_ident(lang_id, env, node, sink)? {
        saw_unresolved = true;
    }
    Ok(saw_unresolved)
}

fn visit_dep_ident(
    lang_id: LanguageId,
    env: &mut DepNodeEnv<'_, '_>,
    node: Node<'_>,
    sink: &mut DepSink<'_>,
) -> Result<bool, ClaimLockError> {
    let is_ref = is_reference_ident_with_ancestors(lang_id, node, env.js_ancestors);
    let is_go_wc = !is_ref
        && env.check_wildcards
        && lang_id == LanguageId::Go
        && matches!(node.kind(), "identifier" | "type_identifier");
    if (!is_ref && !is_go_wc)
        || is_non_import_ident_pos_with_ancestors(node, env.js_ancestors, env.src, Some(env.parsed))
    {
        return Ok(false);
    }
    if is_go_wc {
        return Ok(is_unresolved_non_rust_wildcard_ident(
            lang_id,
            node,
            env.src,
            env.active_imports,
            env.symbol_index,
        ));
    }
    if lang_id == LanguageId::Java {
        let (unqual, anc) = (env.is_java_unqual_call_name, env.js_ancestors);
        emit_java_import_refs(&mut java_emit_ctx(env), node, anc, unqual, sink)?;
        return Ok(false);
    }
    if let Some(scopes) = env.rust_scopes {
        return visit_rust_dep_ident(
            node,
            env.js_ancestors,
            env.src,
            scopes,
            env.rust_shadows,
            env.check_wildcards,
            sink,
        );
    }
    if lang_id == LanguageId::Python && env.active_imports.has_py_cond_imports() {
        emit_py_cond_import_refs(node, env.js_ancestors, env.src, env.active_imports, sink)?;
    }
    if let Some(canonical) = resolve_import_reference_with_ancestors(
        lang_id,
        node,
        env.js_ancestors,
        env.src,
        env.active_imports,
    ) {
        sink.insert(format!("import:{canonical}"))?;
        if is_js_ts_language(lang_id) {
            emit_js_multi_ident_deps_with_ancestors(
                node,
                env.js_ancestors,
                env.src,
                env.active_imports,
                sink,
            )?;
        }
        Ok(false)
    } else {
        Ok(env.check_wildcards
            && is_unresolved_non_rust_wildcard_ident(
                lang_id,
                node,
                env.src,
                env.active_imports,
                env.symbol_index,
            ))
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/treesitter/deps.rs"]
mod tests;
