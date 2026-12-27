use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use tree_sitter::Node;

use crate::errors::ClaimLockError;
use crate::extractors::languages::{MAX_AST_DEPTH, node_text};

use super::ParsedSource;
use super::cache::MAX_AST_NODE_VISITS_PER_EXTRACTION;
use super::java_scope::{
    JavaTypeMembers, cached_direct_java_type_params, cached_java_type_members, is_java_type_decl,
    is_java_type_param_owner,
};
use super::noise::JAVA_LANG_BUILTINS;

#[derive(Clone)]
pub(super) enum EnclosingTypeBinding {
    TypeParam,
    Type(String),
}

struct EnclosingScopeEntry {
    prefix: String,
    simple_name: String,
    members: Option<Arc<JavaTypeMembers>>,
    type_params: Option<Arc<HashSet<String>>>,
}

#[derive(Default)]
pub(super) struct JavaEnclosingTypeScope {
    entries: Vec<EnclosingScopeEntry>,
    resolved: HashMap<String, Option<EnclosingTypeBinding>>,
    last_head: Option<(String, Option<EnclosingTypeBinding>)>,
}

impl JavaEnclosingTypeScope {
    fn build(parsed: &ParsedSource, parent: Option<Node<'_>>) -> Self {
        let src = parsed.source_bytes();
        let mut entries = Vec::new();
        let (mut cur, mut depth) = (parent, 0usize);
        while let Some(node) = cur {
            if depth > MAX_AST_DEPTH {
                return Self::default();
            }
            if is_java_type_decl(node.kind())
                && let Some(n) = node.child_by_field_name("name")
            {
                let simple = node_text(n, src).trim();
                if !simple.is_empty() {
                    entries.push(EnclosingScopeEntry {
                        prefix: String::new(),
                        simple_name: simple.to_owned(),
                        members: Some(cached_java_type_members(parsed, node)),
                        type_params: cached_direct_java_type_params(parsed, node),
                    });
                }
            } else if is_java_type_param_owner(node.kind())
                && let Some(tp) = cached_direct_java_type_params(parsed, node)
            {
                entries.push(EnclosingScopeEntry {
                    prefix: String::new(),
                    simple_name: String::new(),
                    members: None,
                    type_params: Some(tp),
                });
            }
            cur = node.parent();
            depth += 1;
        }
        // Assign qualified prefixes top-down while keeping `entries` ordered innermost-first.
        let mut prefix = String::new();
        for entry in entries.iter_mut().rev() {
            if entry.members.is_some() {
                if !prefix.is_empty() {
                    prefix.push('.');
                }
                prefix.push_str(&entry.simple_name);
                entry.prefix = prefix.clone();
            }
        }
        Self {
            entries,
            resolved: HashMap::new(),
            last_head: None,
        }
    }

    pub(super) fn resolve_head(&mut self, head: &str) -> Option<&EnclosingTypeBinding> {
        if self.entries.is_empty() {
            return None;
        }
        if self
            .last_head
            .as_ref()
            .is_some_and(|(prev, _)| prev == head)
        {
            return self.last_head.as_ref().and_then(|(_, b)| b.as_ref());
        }
        if !self.resolved.contains_key(head) {
            let found = self.entries.iter().find_map(|entry| {
                // JLS §6.4.1: member type shadows enclosing type param, which shadows the type's own name.
                if entry.simple_name != head
                    && entry
                        .members
                        .as_ref()
                        .is_some_and(|m| m.types.contains(head))
                {
                    return Some(EnclosingTypeBinding::Type(format!(
                        "{}.{head}",
                        entry.prefix
                    )));
                }
                if entry
                    .type_params
                    .as_ref()
                    .is_some_and(|tp| tp.contains(head))
                {
                    return Some(EnclosingTypeBinding::TypeParam);
                }
                if !entry.simple_name.is_empty() && entry.simple_name == head {
                    return Some(EnclosingTypeBinding::Type(entry.prefix.clone()));
                }
                None
            });
            self.last_head = Some((head.to_owned(), found.clone()));
            self.resolved.insert(head.to_owned(), found);
        }
        self.resolved.get(head).and_then(Option::as_ref)
    }
}

#[derive(Default)]
pub(super) struct JavaOverloadScopeCache {
    scopes: HashMap<Option<usize>, JavaEnclosingTypeScope>,
    pub(super) param_match_memo: HashMap<(Option<usize>, usize), bool>,
}

impl JavaOverloadScopeCache {
    pub(super) fn scope_for(
        &mut self,
        parsed: &ParsedSource,
        sym_node: Node<'_>,
    ) -> &mut JavaEnclosingTypeScope {
        let parent = sym_node.parent();
        let key = parent.map(|p| p.id());
        self.scopes
            .entry(key)
            .or_insert_with(|| JavaEnclosingTypeScope::build(parsed, parent))
    }
}

pub(super) const STATIC_IMPORT_HASH_THRESHOLD: usize = 32;

pub(super) fn charge_overload_visits(
    visits: &mut usize,
    amount: usize,
    target_label: &str,
) -> Result<(), ClaimLockError> {
    *visits = visits.saturating_add(amount);
    if *visits > MAX_AST_NODE_VISITS_PER_EXTRACTION {
        return Err(ClaimLockError::broken_target(
            target_label,
            format!(
                "AST extraction exceeds maximum of {MAX_AST_NODE_VISITS_PER_EXTRACTION} node visits"
            ),
        ));
    }
    Ok(())
}

pub(super) fn strip_static_prefix(imp: &str) -> &str {
    imp.strip_prefix("static ").unwrap_or(imp)
}

pub(super) fn split_qualified_prefix<'a>(u_base: &'a str, suffix: &str) -> Option<&'a str> {
    u_base.strip_suffix(suffix)?.strip_suffix('.')
}

pub(super) fn is_type_rooted_head(head: &str) -> bool {
    head.chars().next().is_some_and(|c| !c.is_lowercase())
}

pub(super) struct JavaFileTypeEnv<'a> {
    pub(super) type_imports: &'a BTreeMap<String, String>,
    pub(super) static_imports: &'a BTreeMap<String, Vec<String>>,
    pub(super) top_level_types: &'a HashSet<String>,
    wildcard_prefixes: HashSet<&'a str>,
    static_sets: HashMap<&'a str, HashSet<&'a str>>,
    pub(super) pkg: Option<&'a str>,
}

impl<'a> JavaFileTypeEnv<'a> {
    pub(super) fn from_parsed(
        parsed: &'a ParsedSource,
        visits: &mut usize,
        target_label: &str,
    ) -> Result<Self, ClaimLockError> {
        let wildcards = parsed.java_wildcards();
        charge_overload_visits(visits, wildcards.len(), target_label)?;
        let mut wildcard_prefixes = HashSet::with_capacity(wildcards.len());
        for (wc, _) in wildcards {
            if let Some(prefix) = strip_static_prefix(wc).strip_suffix(".*")
                && !prefix.is_empty()
            {
                wildcard_prefixes.insert(prefix);
            }
        }
        Ok(Self {
            type_imports: parsed.java_type_imports(),
            static_imports: parsed.java_static_imports(),
            top_level_types: parsed.java_top_level_types(),
            wildcard_prefixes,
            static_sets: HashMap::new(),
            pkg: parsed.java_package(),
        })
    }

    pub(super) fn matches_wildcards(&self, u_base: &str, suffix: &str) -> bool {
        split_qualified_prefix(u_base, suffix)
            .is_some_and(|prefix| self.wildcard_prefixes.contains(prefix))
    }

    fn ensure_static_set(
        &mut self,
        map_key: &'a str,
        statics: &'a [String],
        visits: &mut usize,
        target_label: &str,
    ) -> Result<(), ClaimLockError> {
        if !self.static_sets.contains_key(map_key) {
            charge_overload_visits(visits, statics.len(), target_label)?;
            let set: HashSet<&'a str> = statics.iter().map(|s| strip_static_prefix(s)).collect();
            self.static_sets.insert(map_key, set);
        }
        Ok(())
    }

    pub(super) fn static_imports_contain(
        &mut self,
        key: &str,
        needle: &str,
        visits: &mut usize,
        target_label: &str,
    ) -> Result<Option<bool>, ClaimLockError> {
        let Some((map_key, statics)) = self.static_imports.get_key_value(key) else {
            return Ok(None);
        };
        if statics.len() <= STATIC_IMPORT_HASH_THRESHOLD {
            let found = statics
                .binary_search_by(|s| strip_static_prefix(s).cmp(needle))
                .is_ok();
            return Ok(Some(found));
        }
        self.ensure_static_set(map_key.as_str(), statics, visits, target_label)?;
        Ok(Some(
            self.static_sets
                .get(map_key.as_str())
                .is_some_and(|set| set.contains(needle)),
        ))
    }

    pub(super) fn static_imports_match_wildcards(
        &mut self,
        key: &str,
        u_base: &str,
        visits: &mut usize,
        target_label: &str,
    ) -> Result<bool, ClaimLockError> {
        if self.wildcard_prefixes.is_empty() {
            return Ok(false);
        }
        let Some((map_key, statics)) = self.static_imports.get_key_value(key) else {
            return Ok(false);
        };
        if self.wildcard_prefixes.len() <= statics.len()
            && statics.len() > STATIC_IMPORT_HASH_THRESHOLD
        {
            self.ensure_static_set(map_key.as_str(), statics, visits, target_label)?;
            let Some(set) = self.static_sets.get(map_key.as_str()) else {
                return Ok(false);
            };
            let mut needle = String::new();
            for &wc in &self.wildcard_prefixes {
                charge_overload_visits(visits, 1, target_label)?;
                needle.clear();
                needle.push_str(wc);
                needle.push('.');
                needle.push_str(u_base);
                if set.contains(needle.as_str()) {
                    return Ok(true);
                }
            }
            return Ok(false);
        }
        for s in statics {
            charge_overload_visits(visits, 1, target_label)?;
            if self.matches_wildcards(strip_static_prefix(s), u_base) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub(super) fn static_imports_match_nested_wildcards(
        &mut self,
        key: &str,
        mid_opt: Option<&str>,
        visits: &mut usize,
        target_label: &str,
    ) -> Result<bool, ClaimLockError> {
        if self.wildcard_prefixes.is_empty() {
            return Ok(false);
        }
        let Some((map_key, statics)) = self.static_imports.get_key_value(key) else {
            return Ok(false);
        };
        if self.wildcard_prefixes.len() <= statics.len()
            && statics.len() > STATIC_IMPORT_HASH_THRESHOLD
        {
            self.ensure_static_set(map_key.as_str(), statics, visits, target_label)?;
            let Some(set) = self.static_sets.get(map_key.as_str()) else {
                return Ok(false);
            };
            for &wc in &self.wildcard_prefixes {
                charge_overload_visits(visits, 1, target_label)?;
                let expected = match mid_opt {
                    None => wc,
                    Some(mid) => {
                        let Some(prefix) = split_qualified_prefix(wc, mid) else {
                            continue;
                        };
                        prefix
                    }
                };
                if set.contains(expected) {
                    return Ok(true);
                }
            }
            return Ok(false);
        }
        let mut buf = String::new();
        for s in statics {
            charge_overload_visits(visits, 1, target_label)?;
            let s_fqn = strip_static_prefix(s);
            let wc = match mid_opt {
                None => s_fqn,
                Some(mid) => {
                    buf.clear();
                    buf.push_str(s_fqn);
                    buf.push('.');
                    buf.push_str(mid);
                    buf.as_str()
                }
            };
            if self.wildcard_prefixes.contains(wc) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub(super) fn static_imports_match_other_static(
        &mut self,
        c_key: &str,
        u_head: &str,
        u_tail: &str,
        visits: &mut usize,
        target_label: &str,
    ) -> Result<bool, ClaimLockError> {
        let Some((c_map_key, statics_c)) = self.static_imports.get_key_value(c_key) else {
            return Ok(false);
        };
        let Some(statics_u) = self.static_imports.get(u_head) else {
            return Ok(false);
        };
        if statics_u.len() <= statics_c.len() && statics_c.len() > STATIC_IMPORT_HASH_THRESHOLD {
            self.ensure_static_set(c_map_key.as_str(), statics_c, visits, target_label)?;
            let Some(set) = self.static_sets.get(c_map_key.as_str()) else {
                return Ok(false);
            };
            let mut needle = String::new();
            for s in statics_u {
                charge_overload_visits(visits, 1, target_label)?;
                needle.clear();
                needle.push_str(strip_static_prefix(s));
                needle.push('.');
                needle.push_str(u_tail);
                if set.contains(needle.as_str()) {
                    return Ok(true);
                }
            }
            return Ok(false);
        }
        for s in statics_c {
            charge_overload_visits(visits, 1, target_label)?;
            if let Some(prefix) = split_qualified_prefix(strip_static_prefix(s), u_tail)
                && self
                    .static_imports_contain(u_head, prefix, visits, target_label)?
                    .unwrap_or(false)
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub(super) fn match_qualified_static_short_hashed(
        &mut self,
        (head, tail, u_base): (&str, &str, &str),
        own_type_params: Option<&HashSet<String>>,
        scope: &mut JavaEnclosingTypeScope,
        visits: &mut usize,
        target_label: &str,
    ) -> Result<bool, ClaimLockError> {
        let Some((u_head, _)) = u_base.split_once('.') else {
            return Ok(false);
        };
        if !is_type_rooted_head(u_head) || own_type_params.is_some_and(|tp| tp.contains(u_head)) {
            return Ok(false);
        }
        let mid_opt = if tail == u_base {
            None
        } else if let Some(mid) = split_qualified_prefix(tail, u_base) {
            Some(mid)
        } else {
            return Ok(false);
        };
        let suffix_storage;
        let suffix_head = match mid_opt {
            None => u_head,
            Some(mid) => {
                suffix_storage = format!("{mid}.{u_head}");
                suffix_storage.as_str()
            }
        };
        if let Some(binding) = scope.resolve_head(u_head) {
            return match binding {
                EnclosingTypeBinding::Type(u_rel) => {
                    let u_fqn_storage;
                    let u_fqn = match self.pkg {
                        Some(p) => {
                            u_fqn_storage = format!("{p}.{u_rel}");
                            u_fqn_storage.as_str()
                        }
                        None => u_rel.as_str(),
                    };
                    let Some(expected) = split_qualified_prefix(u_fqn, suffix_head) else {
                        return Ok(false);
                    };
                    Ok(self
                        .static_imports_contain(head, expected, visits, target_label)?
                        .unwrap_or(false))
                }
                EnclosingTypeBinding::TypeParam => Ok(false),
            };
        }
        if let Some(imp_fqn) = self.type_imports.get(u_head) {
            let Some(expected) = split_qualified_prefix(imp_fqn, suffix_head) else {
                return Ok(false);
            };
            return Ok(self
                .static_imports_contain(head, expected, visits, target_label)?
                .unwrap_or(false));
        }
        if self.top_level_types.contains(u_head) {
            return Ok(false);
        }
        if self.static_imports.contains_key(u_head) {
            return self.static_imports_match_other_static(
                u_head,
                head,
                suffix_head,
                visits,
                target_label,
            );
        }
        self.static_imports_match_nested_wildcards(head, mid_opt, visits, target_label)
    }

    pub(super) fn match_simple_static_qualified_hashed(
        &mut self,
        (c_base, u_base): (&str, &str),
        own_type_params: Option<&HashSet<String>>,
        scope: &mut JavaEnclosingTypeScope,
        visits: &mut usize,
        target_label: &str,
    ) -> Result<bool, ClaimLockError> {
        let Some((u_head, u_tail)) = u_base.split_once('.') else {
            return Ok(false);
        };
        if !is_type_rooted_head(u_head) || own_type_params.is_some_and(|tp| tp.contains(u_head)) {
            return Ok(false);
        }
        if let Some(binding) = scope.resolve_head(u_head) {
            return match binding {
                EnclosingTypeBinding::Type(u_rel) => {
                    let Some(pkg) = self.pkg else {
                        return Ok(false);
                    };
                    let needle = format!("{pkg}.{u_rel}.{u_tail}");
                    Ok(self
                        .static_imports_contain(c_base, &needle, visits, target_label)?
                        .unwrap_or(false))
                }
                EnclosingTypeBinding::TypeParam => Ok(false),
            };
        }
        if let Some(imp_fqn) = self.type_imports.get(u_head) {
            let needle = format!("{imp_fqn}.{u_tail}");
            return Ok(self
                .static_imports_contain(c_base, &needle, visits, target_label)?
                .unwrap_or(false));
        }
        if self.top_level_types.contains(u_head) {
            let Some(pkg) = self.pkg else {
                return Ok(false);
            };
            let needle = format!("{pkg}.{u_base}");
            return Ok(self
                .static_imports_contain(c_base, &needle, visits, target_label)?
                .unwrap_or(false));
        }
        if self.static_imports.contains_key(u_head) {
            return self.static_imports_match_other_static(
                c_base,
                u_head,
                u_tail,
                visits,
                target_label,
            );
        }
        if let Some(pkg) = self.pkg {
            let needle = format!("{pkg}.{u_base}");
            if self
                .static_imports_contain(c_base, &needle, visits, target_label)?
                .unwrap_or(false)
            {
                return Ok(true);
            }
        }
        if JAVA_LANG_BUILTINS.contains(&u_head) {
            let needle = format!("java.lang.{u_base}");
            if self
                .static_imports_contain(c_base, &needle, visits, target_label)?
                .unwrap_or(false)
            {
                return Ok(true);
            }
        }
        self.static_imports_match_wildcards(c_base, u_base, visits, target_label)
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/treesitter/java_overload_env.rs"]
mod tests;
