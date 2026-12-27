use std::collections::HashSet;

use tree_sitter::Node;

use crate::errors::ClaimLockError;
use crate::extractors::languages::{format_formal_parameters, java_callable_params_node};

use super::ParsedSource;
use super::java_overload_env::{
    EnclosingTypeBinding, JavaEnclosingTypeScope, JavaFileTypeEnv, JavaOverloadScopeCache,
    STATIC_IMPORT_HASH_THRESHOLD, charge_overload_visits, is_type_rooted_head,
    split_qualified_prefix, strip_static_prefix,
};
use super::java_scope::{cached_direct_java_type_params, is_java_type_param_owner};
use super::noise::JAVA_LANG_BUILTINS;

pub(super) fn split_java_overload_params(norm_selector: &str) -> Option<&str> {
    let (_, rest) = norm_selector.split_once('(')?;
    rest.strip_suffix(')')
}

fn split_java_param_suffix(param: &str) -> (&str, &str) {
    let mut base = param;
    if let Some(rest) = base.strip_suffix("...") {
        base = rest;
    }
    while let Some(rest) = base.strip_suffix("[]") {
        base = rest;
    }
    (base, &param[base.len()..])
}

fn matches_qualified_with_prefix(u_base: &str, prefix: &str, suffix: &str) -> bool {
    u_base.len() == prefix.len() + 1 + suffix.len()
        && u_base.starts_with(prefix)
        && u_base.as_bytes().get(prefix.len()) == Some(&b'.')
        && u_base.ends_with(suffix)
}

fn java_matches_rel_or_pkg(u_base: &str, pkg: Option<&str>, rel: &str) -> bool {
    u_base == rel || pkg.is_some_and(|p| matches_qualified_with_prefix(u_base, p, rel))
}

fn matches_rel_tail(u_base: &str, pkg: Option<&str>, rel: &str, tail: &str) -> bool {
    if u_base.len() == rel.len() + 1 + tail.len()
        && u_base.starts_with(rel)
        && u_base.as_bytes().get(rel.len()) == Some(&b'.')
        && u_base.ends_with(tail)
    {
        return true;
    }
    pkg.is_some_and(|p| {
        u_base.len() == p.len() + 1 + rel.len() + 1 + tail.len()
            && u_base.starts_with(p)
            && u_base.as_bytes().get(p.len()) == Some(&b'.')
            && u_base[p.len() + 1..].starts_with(rel)
            && u_base.as_bytes().get(p.len() + 1 + rel.len()) == Some(&b'.')
            && u_base.ends_with(tail)
    })
}

fn eq_dotted_pair(a1: &str, a2: &str, b1: &str, b2: &str) -> bool {
    a1.len() + a2.len() == b1.len() + b2.len()
        && a1
            .bytes()
            .chain(*b".")
            .chain(a2.bytes())
            .eq(b1.bytes().chain(*b".").chain(b2.bytes()))
}

fn matches_rel_via_scope(
    u_base: &str,
    env: &JavaFileTypeEnv<'_>,
    own_type_params: Option<&HashSet<String>>,
    scope: &mut JavaEnclosingTypeScope,
    c_rel: &str,
    c_tail: Option<&str>,
) -> bool {
    let Some((u_head, u_tail)) = u_base.split_once('.') else {
        return false;
    };
    if !is_type_rooted_head(u_head) || own_type_params.is_some_and(|tp| tp.contains(u_head)) {
        return false;
    }
    match scope.resolve_head(u_head) {
        Some(EnclosingTypeBinding::Type(u_rel)) => match c_tail {
            Some(tail) => eq_dotted_pair(u_rel, u_tail, c_rel, tail),
            None => matches_qualified_with_prefix(c_rel, u_rel, u_tail),
        },
        Some(EnclosingTypeBinding::TypeParam) => false,
        None => match c_tail {
            Some(_) => false,
            None => {
                !env.type_imports.contains_key(u_head)
                    && (env.top_level_types.contains(u_head)
                        || !env.static_imports.contains_key(u_head))
                    && java_matches_rel_or_pkg(u_base, env.pkg, c_rel)
            }
        },
    }
}

fn match_fqn_cand_via_user_head(
    env: &mut JavaFileTypeEnv<'_>,
    u_base: &str,
    c_base: &str,
    own_type_params: Option<&HashSet<String>>,
    scope: &mut JavaEnclosingTypeScope,
    visits: &mut usize,
    target_label: &str,
) -> Result<Option<bool>, ClaimLockError> {
    let Some((u_head, u_tail)) = u_base.split_once('.') else {
        return Ok(None);
    };
    if !is_type_rooted_head(u_head) {
        return Ok(None);
    }
    if own_type_params.is_some_and(|tp| tp.contains(u_head)) || scope.resolve_head(u_head).is_some()
    {
        return Ok(Some(false));
    }
    if let Some(imp_fqn) = env.type_imports.get(u_head) {
        return Ok(Some(matches_qualified_with_prefix(c_base, imp_fqn, u_tail)));
    }
    if env.top_level_types.contains(u_head) {
        return Ok(Some(false));
    }
    if env.static_imports.contains_key(u_head) {
        let Some(prefix) = split_qualified_prefix(c_base, u_tail) else {
            return Ok(Some(false));
        };
        return Ok(Some(
            env.static_imports_contain(u_head, prefix, visits, target_label)?
                .unwrap_or(false),
        ));
    }
    if JAVA_LANG_BUILTINS.contains(&u_head)
        && matches_qualified_with_prefix(c_base, "java.lang", u_base)
    {
        return Ok(Some(true));
    }
    if env.matches_wildcards(c_base, u_base) {
        return Ok(Some(true));
    }
    Ok(None)
}

fn match_imported_fqn(
    env: &mut JavaFileTypeEnv<'_>,
    u_base: &str,
    c_fqn: &str,
    own_type_params: Option<&HashSet<String>>,
    scope: &mut JavaEnclosingTypeScope,
    visits: &mut usize,
    target_label: &str,
) -> Result<Option<bool>, ClaimLockError> {
    if c_fqn == u_base {
        return Ok(Some(true));
    }
    if let Some(c_rel) = match env.pkg {
        Some(p) => c_fqn.strip_prefix(p).and_then(|r| r.strip_prefix('.')),
        None => Some(c_fqn),
    } && matches_rel_via_scope(u_base, env, own_type_params, scope, c_rel, None)
    {
        return Ok(Some(true));
    }
    match_fqn_cand_via_user_head(
        env,
        u_base,
        c_fqn,
        own_type_params,
        scope,
        visits,
        target_label,
    )
}

fn match_simple_static_qualified(
    env: &mut JavaFileTypeEnv<'_>,
    c_base: &str,
    u_base: &str,
    own_type_params: Option<&HashSet<String>>,
    scope: &mut JavaEnclosingTypeScope,
    visits: &mut usize,
    target_label: &str,
) -> Result<bool, ClaimLockError> {
    let Some(statics) = env.static_imports.get(c_base) else {
        return Ok(false);
    };
    if statics.len() <= STATIC_IMPORT_HASH_THRESHOLD {
        for s in statics {
            charge_overload_visits(visits, 1, target_label)?;
            if match_imported_fqn(
                env,
                u_base,
                strip_static_prefix(s),
                own_type_params,
                scope,
                visits,
                target_label,
            )?
            .unwrap_or(false)
            {
                return Ok(true);
            }
        }
        return Ok(false);
    }
    env.match_simple_static_qualified_hashed(
        (c_base, u_base),
        own_type_params,
        scope,
        visits,
        target_label,
    )
}

fn java_param_matches_qualified(
    env: &mut JavaFileTypeEnv<'_>,
    user_param: &str,
    cand_param: &str,
    own_type_params: Option<&HashSet<String>>,
    scope: &mut JavaEnclosingTypeScope,
    visits: &mut usize,
    target_label: &str,
) -> Result<bool, ClaimLockError> {
    let (u_base, u_suffix) = split_java_param_suffix(user_param);
    let (c_base, c_suffix) = split_java_param_suffix(cand_param);
    if u_suffix != c_suffix || u_base.is_empty() || c_base.is_empty() {
        return Ok(false);
    }
    if !u_base.contains('.') {
        return Ok(c_base.rsplit('.').next() == Some(u_base));
    }
    // JLS §6.3 / §6.4.1 / §6.5.5.1: resolve `head` innermost-to-outermost so inner member types
    // shadow outer type parameters, while a closer type parameter still shadows outer types/imports.
    let split = c_base.split_once('.');
    let head = split.map_or(c_base, |(h, _)| h);
    if own_type_params.is_some_and(|tp| tp.contains(head)) {
        return Ok(false);
    }
    let enclosing_binding = scope.resolve_head(head).cloned();
    if matches!(enclosing_binding, Some(EnclosingTypeBinding::TypeParam)) {
        return Ok(false);
    }
    if let Some((_, tail)) = split {
        return match_qualified_cand(
            env,
            (u_base, c_base, head, tail),
            enclosing_binding,
            own_type_params,
            scope,
            visits,
            target_label,
        );
    }
    // JLS §6.5.5.1 / §7.5 precedence for simple type names:
    // 1. Enclosing type declarations & their member types
    if let Some(EnclosingTypeBinding::Type(rel)) = enclosing_binding {
        return Ok(java_matches_rel_or_pkg(u_base, env.pkg, &rel)
            || matches_rel_via_scope(u_base, env, own_type_params, scope, &rel, None));
    }
    // 2. Single-type imports
    if let Some(imp_fqn) = env.type_imports.get(c_base) {
        return Ok(match_imported_fqn(
            env,
            u_base,
            imp_fqn,
            own_type_params,
            scope,
            visits,
            target_label,
        )?
        .unwrap_or(false));
    }
    // 3. Top-level types declared in the same compilation unit
    if env.top_level_types.contains(c_base) {
        return Ok(env
            .pkg
            .is_some_and(|p| matches_qualified_with_prefix(u_base, p, c_base)));
    }
    // 4. Single-static imports (do not fall through to same-package)
    if let Some(found) = env.static_imports_contain(c_base, u_base, visits, target_label)? {
        if found {
            return Ok(true);
        }
        return match_simple_static_qualified(
            env,
            c_base,
            u_base,
            own_type_params,
            scope,
            visits,
            target_label,
        );
    }
    // 5. Same-package types, 6. java.lang.*, 7. wildcard imports
    Ok(env
        .pkg
        .is_some_and(|p| matches_qualified_with_prefix(u_base, p, c_base))
        || matches_qualified_with_prefix(u_base, "java.lang", c_base)
        || env.matches_wildcards(u_base, c_base))
}

fn match_imported_fqn_bool(
    env: &mut JavaFileTypeEnv<'_>,
    u_base: &str,
    c_fqn: &str,
    own_type_params: Option<&HashSet<String>>,
    scope: &mut JavaEnclosingTypeScope,
    visits: &mut usize,
    target_label: &str,
) -> Result<bool, ClaimLockError> {
    Ok(match_imported_fqn(
        env,
        u_base,
        c_fqn,
        own_type_params,
        scope,
        visits,
        target_label,
    )?
    .unwrap_or(false))
}

fn match_qualified_enclosing_cand(
    env: &mut JavaFileTypeEnv<'_>,
    (u_base, c_base, head, tail): (&str, &str, &str, &str),
    rel: &str,
    own_type_params: Option<&HashSet<String>>,
    scope: &mut JavaEnclosingTypeScope,
    visits: &mut usize,
    target_label: &str,
) -> Result<bool, ClaimLockError> {
    if matches_rel_tail(u_base, env.pkg, rel, tail)
        || (is_type_rooted_head(head) && u_base == c_base)
        || matches_rel_via_scope(u_base, env, own_type_params, scope, rel, Some(tail))
    {
        return Ok(true);
    }
    let canonical = match env.pkg {
        Some(p) => format!("{p}.{rel}.{tail}"),
        None => format!("{rel}.{tail}"),
    };
    match_imported_fqn_bool(
        env,
        u_base,
        &canonical,
        own_type_params,
        scope,
        visits,
        target_label,
    )
}

fn match_qualified_top_level_cand(
    env: &mut JavaFileTypeEnv<'_>,
    (u_base, c_base): (&str, &str),
    own_type_params: Option<&HashSet<String>>,
    scope: &mut JavaEnclosingTypeScope,
    visits: &mut usize,
    target_label: &str,
) -> Result<bool, ClaimLockError> {
    if java_matches_rel_or_pkg(u_base, env.pkg, c_base) {
        return Ok(true);
    }
    let canonical_storage;
    let canonical = match env.pkg {
        Some(p) => {
            canonical_storage = format!("{p}.{c_base}");
            canonical_storage.as_str()
        }
        None => c_base,
    };
    match_imported_fqn_bool(
        env,
        u_base,
        canonical,
        own_type_params,
        scope,
        visits,
        target_label,
    )
}

fn match_qualified_cand(
    env: &mut JavaFileTypeEnv<'_>,
    (u_base, c_base, head, tail): (&str, &str, &str, &str),
    enclosing_binding: Option<EnclosingTypeBinding>,
    own_type_params: Option<&HashSet<String>>,
    scope: &mut JavaEnclosingTypeScope,
    visits: &mut usize,
    target_label: &str,
) -> Result<bool, ClaimLockError> {
    if let Some(EnclosingTypeBinding::Type(rel)) = enclosing_binding {
        return match_qualified_enclosing_cand(
            env,
            (u_base, c_base, head, tail),
            &rel,
            own_type_params,
            scope,
            visits,
            target_label,
        );
    }
    if let Some(imp_fqn) = env.type_imports.get(head) {
        if is_type_rooted_head(head) && u_base == c_base {
            return Ok(true);
        }
        let canonical = format!("{imp_fqn}.{tail}");
        return match_imported_fqn_bool(
            env,
            u_base,
            &canonical,
            own_type_params,
            scope,
            visits,
            target_label,
        );
    }
    if env.top_level_types.contains(head) {
        return match_qualified_top_level_cand(
            env,
            (u_base, c_base),
            own_type_params,
            scope,
            visits,
            target_label,
        );
    }
    if let Some(statics) = env.static_imports.get(head) {
        return match_qualified_static_cand(
            env,
            statics,
            (u_base, c_base, head, tail),
            own_type_params,
            scope,
            visits,
            target_label,
        );
    }
    if match_unresolved_cand_via_user_imports(
        env,
        (u_base, c_base, head),
        own_type_params,
        scope,
        visits,
        target_label,
    )? {
        return Ok(true);
    }
    if let Some(matched) = match_imported_fqn(
        env,
        u_base,
        c_base,
        own_type_params,
        scope,
        visits,
        target_label,
    )? {
        return Ok(matched);
    }
    Ok(env
        .pkg
        .is_some_and(|p| matches_qualified_with_prefix(u_base, p, c_base))
        || matches_qualified_with_prefix(u_base, "java.lang", c_base)
        || env.matches_wildcards(u_base, c_base))
}

fn match_qualified_static_cand(
    env: &mut JavaFileTypeEnv<'_>,
    statics: &[String],
    (u_base, c_base, head, tail): (&str, &str, &str, &str),
    own_type_params: Option<&HashSet<String>>,
    scope: &mut JavaEnclosingTypeScope,
    visits: &mut usize,
    target_label: &str,
) -> Result<bool, ClaimLockError> {
    if is_type_rooted_head(head) && u_base == c_base {
        return Ok(true);
    }
    if let Some(prefix) = split_qualified_prefix(u_base, tail) {
        if env
            .static_imports_contain(head, prefix, visits, target_label)?
            .unwrap_or(false)
        {
            return Ok(true);
        }
        return match_simple_static_qualified(
            env,
            head,
            prefix,
            own_type_params,
            scope,
            visits,
            target_label,
        );
    }
    if statics.len() <= STATIC_IMPORT_HASH_THRESHOLD {
        for s in statics {
            charge_overload_visits(visits, 1, target_label)?;
            let canonical = format!("{}.{tail}", strip_static_prefix(s));
            if match_imported_fqn_bool(
                env,
                u_base,
                &canonical,
                own_type_params,
                scope,
                visits,
                target_label,
            )? {
                return Ok(true);
            }
        }
        return Ok(false);
    }
    env.match_qualified_static_short_hashed(
        (head, tail, u_base),
        own_type_params,
        scope,
        visits,
        target_label,
    )
}

fn match_unresolved_cand_via_user_imports(
    env: &mut JavaFileTypeEnv<'_>,
    (u_base, c_base, c_head): (&str, &str, &str),
    own_type_params: Option<&HashSet<String>>,
    scope: &mut JavaEnclosingTypeScope,
    visits: &mut usize,
    target_label: &str,
) -> Result<bool, ClaimLockError> {
    let Some((u_head, u_tail)) = u_base.split_once('.') else {
        return Ok(false);
    };
    if !is_type_rooted_head(u_head)
        || own_type_params.is_some_and(|tp| tp.contains(u_head))
        || scope.resolve_head(u_head).is_some()
    {
        return Ok(false);
    }
    if let Some(imp_fqn) = env.type_imports.get(u_head) {
        let u_fqn = format!("{imp_fqn}.{u_tail}");
        return Ok(u_fqn == c_base
            || (is_type_rooted_head(c_head)
                && (env
                    .pkg
                    .is_some_and(|p| matches_qualified_with_prefix(&u_fqn, p, c_base))
                    || (JAVA_LANG_BUILTINS.contains(&c_head)
                        && matches_qualified_with_prefix(&u_fqn, "java.lang", c_base))
                    || env.matches_wildcards(&u_fqn, c_base))));
    }
    if !env.top_level_types.contains(u_head) && env.static_imports.contains_key(u_head) {
        let Some(c_prefix) = split_qualified_prefix(c_base, u_tail) else {
            return Ok(false);
        };
        if c_prefix.contains('.') {
            return match_simple_static_qualified(
                env,
                u_head,
                c_prefix,
                own_type_params,
                scope,
                visits,
                target_label,
            );
        }
    }
    Ok(false)
}

pub(super) fn java_candidate_matches_qualified_params(
    parsed: &ParsedSource,
    env: &mut JavaFileTypeEnv<'_>,
    sym_node: Node<'_>,
    user_params: &str,
    scope_cache: &mut JavaOverloadScopeCache,
    visits: &mut usize,
    target_label: &str,
) -> Result<bool, ClaimLockError> {
    let Some(params_node) = java_callable_params_node(sym_node) else {
        return Ok(false);
    };
    let own_tp = is_java_type_param_owner(sym_node.kind())
        .then(|| cached_direct_java_type_params(parsed, sym_node))
        .flatten();
    let memo_key = own_tp
        .is_none()
        .then(|| (sym_node.parent().map(|p| p.id()), params_node.id()));
    if let Some(key) = memo_key
        && let Some(&cached) = scope_cache.param_match_memo.get(&key)
    {
        return Ok(cached);
    }
    let cand_params = parsed.get_or_insert_java_callable_params(params_node.id(), || {
        format_formal_parameters(params_node, parsed.source_bytes(), true)
    });
    let matched = if user_params.is_empty() || cand_params.is_empty() {
        user_params == cand_params.as_ref()
    } else {
        let scope = scope_cache.scope_for(parsed, sym_node);
        let mut u_iter = user_params.split(',');
        let mut c_iter = cand_params.split(',');
        loop {
            match (u_iter.next(), c_iter.next()) {
                (Some(up), Some(cp)) => {
                    charge_overload_visits(visits, 1, target_label)?;
                    if !java_param_matches_qualified(
                        env,
                        up,
                        cp,
                        own_tp.as_deref(),
                        scope,
                        visits,
                        target_label,
                    )? {
                        break false;
                    }
                }
                (None, None) => break true,
                _ => break false,
            }
        }
    };
    if let Some(key) = memo_key {
        scope_cache.param_match_memo.insert(key, matched);
    }
    Ok(matched)
}

pub(super) struct JavaOverloadMatcher<'a> {
    user_params: Option<&'a str>,
    env: Option<JavaFileTypeEnv<'a>>,
    cache: JavaOverloadScopeCache,
    visits: usize,
}

impl<'a> JavaOverloadMatcher<'a> {
    pub(super) fn new(
        parsed: &'a ParsedSource,
        user_params: Option<&'a str>,
        target_label: &str,
    ) -> Result<Self, ClaimLockError> {
        let mut visits = 0usize;
        let env = user_params
            .map(|_| JavaFileTypeEnv::from_parsed(parsed, &mut visits, target_label))
            .transpose()?;
        Ok(Self {
            user_params,
            env,
            cache: JavaOverloadScopeCache::default(),
            visits,
        })
    }

    pub(super) fn charge(
        &mut self,
        amount: usize,
        target_label: &str,
    ) -> Result<(), ClaimLockError> {
        charge_overload_visits(&mut self.visits, amount, target_label)
    }

    pub(super) fn matches(
        &mut self,
        parsed: &ParsedSource,
        primary: Node<'_>,
        target_label: &str,
    ) -> Result<bool, ClaimLockError> {
        let (Some(user_params), Some(env)) = (self.user_params, self.env.as_mut()) else {
            return Ok(true);
        };
        java_candidate_matches_qualified_params(
            parsed,
            env,
            primary,
            user_params,
            &mut self.cache,
            &mut self.visits,
            target_label,
        )
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/treesitter/java_overloads.rs"]
mod tests;
