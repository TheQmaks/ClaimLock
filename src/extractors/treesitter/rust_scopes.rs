use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use tree_sitter::Node;

use crate::errors::ClaimLockError;
use crate::extractors::languages::{MAX_AST_DEPTH, extract_rust_scope_imports};

use super::deps::{DepAccum, DepSink, DepWalkEvent, ast_depth_error};
use super::rust_items::inline_mod_name;
pub(super) use super::rust_items::{collect_rust_root_scope_info, emit_rust_relative_scoped_refs};
use super::rust_local_shadows::{
    RustNs, RustOwnItems, cached_rust_container_scan, collect_rust_scope_own_items,
};
use super::rust_resolve_helpers::{InlineItemNs, ResolvedTargets, TargetDepths};
pub(super) use super::rust_use_select::{
    mark_visited, rust_path_budget_error, rust_scope_depth_error,
};
use super::{ExtractionBudget, ParsedSource};

pub(super) const MAX_TRACKED_FRAMES: usize = 256;
pub(super) const MAX_RUST_MOD_NESTING_DEPTH: usize = 32;
pub(super) const MAX_SCOPE_RESOLVE_DEPTH: usize = MAX_TRACKED_FRAMES;
pub(super) const MAX_FRAME_CACHE_ENTRIES: usize = 4_096;
const MAX_WALK_STEPS_PER_SYNC: usize = 65_536;

#[derive(Debug)]
pub(super) struct RustCachedScopeContainer {
    pub(super) map: BTreeMap<String, String>,
    pub(super) extra_uses: BTreeMap<String, Vec<String>>,
    pub(super) externs: BTreeMap<String, String>,
    pub(super) all: BTreeSet<String>,
    pub(super) globs: Vec<String>,
    pub(super) exhausted: bool,
    pub(super) byte_size: usize,
    pub(super) own_items: RustOwnItems,
}

#[derive(Debug, Default)]
pub(super) struct RustRootScopeInfo {
    pub(super) use_map: BTreeMap<String, String>,
    pub(super) extra_uses: BTreeMap<String, Vec<String>>,
    pub(super) externs: BTreeMap<String, String>,
    pub(super) globs: Vec<String>,
    pub(super) own_items: RustOwnItems,
}

#[derive(Debug)]
pub(super) enum RustFrameData<'a> {
    Borrowed {
        map: &'a BTreeMap<String, String>,
        extra_uses: &'a BTreeMap<String, Vec<String>>,
        externs: &'a BTreeMap<String, String>,
        items: &'a RustOwnItems,
    },
    #[cfg(test)]
    Owned {
        map: BTreeMap<String, String>,
        extra_uses: BTreeMap<String, Vec<String>>,
        externs: BTreeMap<String, String>,
        items: Box<RustOwnItems>,
    },
    Cached(Arc<RustCachedScopeContainer>),
}

impl<'a> RustFrameData<'a> {
    pub(super) fn map(&self) -> &BTreeMap<String, String> {
        match self {
            Self::Borrowed { map, .. } => map,
            #[cfg(test)]
            Self::Owned { map, .. } => map,
            Self::Cached(c) => &c.map,
        }
    }

    pub(super) fn extra_uses(&self, name: &str) -> &[String] {
        let map = match self {
            Self::Borrowed { extra_uses, .. } => extra_uses,
            #[cfg(test)]
            Self::Owned { extra_uses, .. } => extra_uses,
            Self::Cached(c) => &c.extra_uses,
        };
        map.get(name).map_or(&[], Vec::as_slice)
    }

    pub(super) fn externs(&self) -> Option<&BTreeMap<String, String>> {
        let ext = match self {
            Self::Borrowed { externs, .. } => externs,
            #[cfg(test)]
            Self::Owned { externs, .. } => externs,
            Self::Cached(c) => &c.externs,
        };
        (!ext.is_empty()).then_some(ext)
    }

    pub(super) fn items(&self) -> &RustOwnItems {
        match self {
            Self::Borrowed { items, .. } => items,
            #[cfg(test)]
            Self::Owned { items, .. } => items.as_ref(),
            Self::Cached(c) => &c.own_items,
        }
    }

    pub(super) fn borrowed_use_str(&self, name: &str, raw: &str) -> Option<Cow<'a, str>> {
        match self {
            Self::Borrowed {
                map, extra_uses, ..
            } => {
                if let Some(first) = map.get(name)
                    && first == raw
                {
                    return Some(Cow::Borrowed(first.as_str()));
                }
                extra_uses
                    .get(name)?
                    .iter()
                    .find(|s| s.as_str() == raw)
                    .map(|s| Cow::Borrowed(s.as_str()))
            }
            #[cfg(test)]
            Self::Owned { .. } => Some(Cow::Owned(raw.to_owned())),
            Self::Cached(_) => Some(Cow::Owned(raw.to_owned())),
        }
    }

    pub(super) fn borrowed_extern_str(&self, name: &str) -> Option<Cow<'a, str>> {
        match self {
            Self::Borrowed { externs, .. } => externs.get(name).map(|s| Cow::Borrowed(s.as_str())),
            #[cfg(test)]
            Self::Owned { externs, .. } => externs.get(name).map(|s| Cow::Owned(s.clone())),
            Self::Cached(c) => c.externs.get(name).map(|s| Cow::Owned(s.clone())),
        }
    }
}

type FrameRelCache = HashMap<(String, RustNs, bool), (Option<ResolvedTargets>, bool)>;
type FrameIdentCache = HashMap<(String, RustNs, bool), Option<(ResolvedTargets, TargetDepths)>>;
type FrameLocalItemCache = HashMap<(String, RustNs, bool), bool>;
type FrameInlineNsCache = HashMap<(String, bool), InlineItemNs>;

const REACHABLE_MAP: u8 = 1 << 0;
const REACHABLE_EXTERNS: u8 = 1 << 1;
const REACHABLE_VALUES: u8 = 1 << 2;
const REACHABLE_TYPES: u8 = 1 << 3;
const REACHABLE_CONSTS: u8 = 1 << 4;

fn own_reachable_flags(has_map: bool, has_externs: bool, items: &RustOwnItems) -> u8 {
    let mut flags = 0u8;
    if has_map {
        flags |= REACHABLE_MAP;
    }
    if has_externs {
        flags |= REACHABLE_EXTERNS;
    }
    if !items.values.is_empty() {
        flags |= REACHABLE_VALUES;
    }
    if !items.types.is_empty() {
        flags |= REACHABLE_TYPES;
    }
    if !items.consts.is_empty() {
        flags |= REACHABLE_CONSTS;
    }
    flags
}

#[derive(Debug)]
pub(super) struct RustScopeFrame<'a> {
    pub(super) data: RustFrameData<'a>,
    pub(super) glob_frames: Vec<usize>,
    pub(super) external_globs: Vec<String>,
    pub(super) globs_emitted: Cell<bool>,
    pub(super) is_mod: bool,
    pub(super) mod_path: Option<Vec<String>>,
    pub(super) reachable_flags: u8,
    pub(super) rel_cache: RefCell<FrameRelCache>,
    pub(super) ident_cache: RefCell<FrameIdentCache>,
    pub(super) local_item_cache: RefCell<FrameLocalItemCache>,
    pub(super) inline_ns_cache: RefCell<FrameInlineNsCache>,
}

impl RustScopeFrame<'_> {
    pub(super) fn clear_caches(&self) {
        self.rel_cache.borrow_mut().clear();
        self.ident_cache.borrow_mut().clear();
        self.local_item_cache.borrow_mut().clear();
        self.inline_ns_cache.borrow_mut().clear();
    }
    pub(super) fn reachable_has_imports(&self, ns: RustNs) -> bool {
        let mask = if ns == RustNs::Type {
            REACHABLE_MAP | REACHABLE_EXTERNS
        } else {
            REACHABLE_MAP
        };
        (self.reachable_flags & mask) != 0
    }

    pub(super) fn reachable_has_items(&self, ns: RustNs, allow_const: bool) -> bool {
        let mask = match ns {
            RustNs::Value => REACHABLE_VALUES,
            RustNs::Type if allow_const => REACHABLE_TYPES | REACHABLE_CONSTS,
            RustNs::Type => REACHABLE_TYPES,
            RustNs::Macro => return false,
        };
        (self.reachable_flags & mask) != 0
    }
}

/// Parent-linked stack of Rust inline module and block import scopes.
///
/// Frame 0 borrows the file's top-level import map and item set without cloning. Each nested
/// `mod_item` or Rust `block` with local imports/items pushes a lightweight frame linking
/// `use super::*;` / `use crate::*;` globs to ancestor module frames in O(1), with cached
/// active-glob queries, per-frame relative resolution memoization, and budgeted walk steps.
#[derive(Debug)]
pub(super) struct RustModScopes<'a> {
    pub(super) frames: Vec<RustScopeFrame<'a>>,
    pub(super) root_externs: &'a BTreeMap<String, String>,
    pub(super) parsed: Option<&'a ParsedSource>,
    mod_depth: usize,
    pub(super) overflowed: Cell<bool>,
    pub(super) path_limit_exceeded: Cell<bool>,
    step_limit_exceeded: Cell<bool>,
    walk_steps: Cell<usize>,
    extra_visits: Cell<usize>,
    extra_bytes: Cell<usize>,
    charged_containers: RefCell<HashSet<(usize, bool)>>,
    pub(super) active_ext_globs_cache: Cell<Option<bool>>,
}

impl<'a> RustModScopes<'a> {
    pub(super) fn new(
        root_map: &'a BTreeMap<String, String>,
        root_info: &'a RustRootScopeInfo,
    ) -> Self {
        let items = &root_info.own_items;
        let has_globs = !root_info.globs.is_empty();
        Self {
            frames: vec![RustScopeFrame {
                data: RustFrameData::Borrowed {
                    map: root_map,
                    extra_uses: &root_info.extra_uses,
                    externs: &root_info.externs,
                    items,
                },
                glob_frames: Vec::new(),
                external_globs: root_info.globs.clone(),
                globs_emitted: Cell::new(false),
                is_mod: true,
                mod_path: None,
                reachable_flags: own_reachable_flags(
                    !root_map.is_empty(),
                    !root_info.externs.is_empty(),
                    items,
                ),
                rel_cache: RefCell::new(HashMap::new()),
                ident_cache: RefCell::new(HashMap::new()),
                local_item_cache: RefCell::new(HashMap::new()),
                inline_ns_cache: RefCell::new(HashMap::new()),
            }],
            root_externs: &root_info.externs,
            parsed: None,
            mod_depth: 0,
            overflowed: Cell::new(false),
            path_limit_exceeded: Cell::new(false),
            step_limit_exceeded: Cell::new(false),
            walk_steps: Cell::new(0),
            extra_visits: Cell::new(0),
            extra_bytes: Cell::new(0),
            charged_containers: RefCell::new(HashSet::new()),
            active_ext_globs_cache: Cell::new(Some(has_globs)),
        }
    }

    pub(super) fn charge_container_once(
        &self,
        id: usize,
        is_scope: bool,
        visits: usize,
        bytes: usize,
    ) {
        if self.charged_containers.borrow_mut().insert((id, is_scope)) {
            self.extra_visits
                .set(self.extra_visits.get().saturating_add(visits));
            self.extra_bytes
                .set(self.extra_bytes.get().saturating_add(bytes));
        }
    }

    pub(super) fn charge_step(&self) -> bool {
        let next = self.walk_steps.get().saturating_add(1);
        self.walk_steps.set(next);
        if next > MAX_WALK_STEPS_PER_SYNC {
            self.step_limit_exceeded.set(true);
            return false;
        }
        true
    }

    pub(super) fn take_walk_steps(&self) -> usize {
        self.walk_steps.replace(0)
    }

    pub(super) fn has_limit_error(&self) -> bool {
        self.overflowed.get() || self.path_limit_exceeded.get() || self.step_limit_exceeded.get()
    }

    pub(super) fn overflowed(&self) -> bool {
        self.overflowed.get()
    }

    pub(super) fn path_limit_exceeded(&self) -> bool {
        self.path_limit_exceeded.get()
    }

    pub(super) fn step_limit_exceeded(&self) -> bool {
        self.step_limit_exceeded.get()
    }

    pub(super) fn sync_budget_and_limits(
        &self,
        budget: &mut ExtractionBudget,
        target_label: &str,
    ) -> Result<(), ClaimLockError> {
        let steps = self
            .take_walk_steps()
            .saturating_add(self.extra_visits.replace(0));
        if steps > 0 {
            budget.charge_visits(steps, target_label)?;
        }
        let bytes = self.extra_bytes.replace(0);
        if bytes > 0 {
            budget.charge_bytes(bytes, target_label)?;
        }
        if self.step_limit_exceeded() {
            budget.charge_visits(usize::MAX, target_label)?;
        }
        if self.path_limit_exceeded() {
            return Err(rust_path_budget_error(target_label));
        }
        if self.overflowed() {
            return Err(rust_scope_depth_error(target_label));
        }
        Ok(())
    }

    pub(super) fn save_and_reset_globs_emitted(&self) -> Vec<bool> {
        self.active_ext_globs_cache.set(None);
        self.frames
            .iter()
            .map(|f| f.globs_emitted.replace(false))
            .collect()
    }

    pub(super) fn restore_globs_emitted(&self, saved: &[bool]) {
        self.active_ext_globs_cache.set(None);
        for (f, &flag) in self.frames.iter().zip(saved) {
            f.globs_emitted.set(flag);
        }
    }

    pub(super) fn is_at_root(&self) -> bool {
        self.frames.len() <= 1
    }

    pub(super) fn depth(&self) -> usize {
        self.frames.len()
    }

    pub(super) fn enclosing_mod_frame(&self, mut idx: usize) -> usize {
        while idx > 0 && !self.frames[idx].is_mod {
            idx -= 1;
        }
        idx
    }

    pub(super) fn ancestor_mod_frame(&self, idx: usize, ups: usize) -> Option<usize> {
        let mut cur = self.enclosing_mod_frame(idx);
        for _ in 0..ups {
            if cur == 0 {
                return None;
            }
            cur -= 1;
            while cur > 0 && !self.frames[cur].is_mod {
                cur -= 1;
            }
        }
        Some(cur)
    }

    #[cfg(test)]
    pub(super) fn push_frame(
        &mut self,
        own_map: BTreeMap<String, String>,
        scope_all: &BTreeSet<String>,
        own_items: RustOwnItems,
        is_mod: bool,
    ) {
        self.push_frame_with_data(
            RustFrameData::Owned {
                map: own_map,
                extra_uses: BTreeMap::new(),
                externs: BTreeMap::new(),
                items: Box::new(own_items),
            },
            scope_all.iter().map(String::as_str),
            is_mod,
            None,
        );
    }

    pub(super) fn push_cached_frame(
        &mut self,
        container: Arc<RustCachedScopeContainer>,
        is_mod: bool,
        mod_name: Option<String>,
    ) {
        let globs = container.globs.clone();
        self.push_frame_with_data(
            RustFrameData::Cached(container),
            globs.iter().map(String::as_str),
            is_mod,
            mod_name,
        );
    }

    fn push_frame_with_data<'s>(
        &mut self,
        data: RustFrameData<'a>,
        globs: impl Iterator<Item = &'s str>,
        is_mod: bool,
        mod_name: Option<String>,
    ) {
        if self.frames.len() >= MAX_TRACKED_FRAMES
            || (is_mod && self.mod_depth >= MAX_RUST_MOD_NESTING_DEPTH)
        {
            self.overflowed.set(true);
            return;
        }
        let parent_idx = self.frames.len() - 1;
        let enclosing_mod = self.enclosing_mod_frame(parent_idx);
        let mod_path = if is_mod {
            mod_name.and_then(|name| {
                let mut p = self.frames[parent_idx].mod_path.clone()?;
                p.push(name);
                Some(p)
            })
        } else {
            None
        };
        let mut reachable_flags = own_reachable_flags(
            !data.map().is_empty(),
            data.externs().is_some(),
            data.items(),
        );
        if !is_mod {
            reachable_flags |= self.frames[parent_idx].reachable_flags;
        }
        if is_mod {
            self.mod_depth += 1;
        }
        let raw_globs: Vec<&'s str> = globs.filter(|imp| imp.ends_with("::*")).collect();
        self.frames.push(RustScopeFrame {
            data,
            glob_frames: Vec::new(),
            external_globs: Vec::new(),
            globs_emitted: Cell::new(false),
            is_mod,
            mod_path,
            reachable_flags,
            rel_cache: RefCell::new(HashMap::new()),
            ident_cache: RefCell::new(HashMap::new()),
            local_item_cache: RefCell::new(HashMap::new()),
            inline_ns_cache: RefCell::new(HashMap::new()),
        });
        if !raw_globs.is_empty() {
            self.resolve_pushed_frame_globs(enclosing_mod, is_mod, &raw_globs);
        }
        self.active_ext_globs_cache.set(None);
    }

    pub(super) fn pop_mod(&mut self) {
        if self.frames.len() > 1
            && let Some(popped) = self.frames.pop()
        {
            if popped.is_mod && self.mod_depth > 0 {
                self.mod_depth -= 1;
            }
            self.active_ext_globs_cache.set(None);
        }
    }

    pub(super) fn has_active_external_globs(&self) -> bool {
        if let Some(cached) = self.active_ext_globs_cache.get() {
            return cached;
        }
        let active = self.compute_has_active_external_globs();
        if !self.has_limit_error() {
            self.active_ext_globs_cache.set(Some(active));
        }
        active
    }

    pub(super) fn emit_active_external_globs(
        &self,
        sink: &mut DepSink<'_>,
    ) -> Result<(), ClaimLockError> {
        let mut globs = BTreeSet::new();
        self.collect_active_external_globs(&mut globs);
        sink.extend_from_temp(globs)
    }
}

pub(super) enum RustGlobKind {
    None,
    Ancestor(usize),
    External,
}

fn scope_container_bytes(
    map: &BTreeMap<String, String>,
    extra_uses: &BTreeMap<String, Vec<String>>,
    externs: &BTreeMap<String, String>,
    all: &BTreeSet<String>,
) -> usize {
    let mut total = 0usize;
    for (k, v) in map.iter().chain(externs) {
        total = total.saturating_add(k.len()).saturating_add(v.len());
    }
    for (k, vs) in extra_uses {
        total = total.saturating_add(k.len());
        for v in vs {
            total = total.saturating_add(v.len());
        }
    }
    for imp in all {
        total = total.saturating_add(imp.len());
    }
    total
}

pub(super) fn scope_container_entry_count(container: &RustCachedScopeContainer) -> usize {
    let extra_count: usize = container
        .extra_uses
        .values()
        .fold(0usize, |acc, v| acc.saturating_add(v.len()));
    container
        .map
        .len()
        .saturating_add(extra_count)
        .saturating_add(container.externs.len())
        .saturating_add(container.all.len())
}

pub(super) fn cached_rust_scope_container(
    parsed: &ParsedSource,
    body: Node<'_>,
) -> Arc<RustCachedScopeContainer> {
    parsed.get_or_insert_rust_scope_container(body.id(), || {
        let src = parsed.source_bytes();
        let scope = extract_rust_scope_imports(body, src);
        let globs = scope
            .all
            .iter()
            .filter(|imp| imp.ends_with("::*"))
            .cloned()
            .collect();
        let byte_size =
            scope_container_bytes(&scope.map, &scope.extra_uses, &scope.externs, &scope.all);
        let own_items = collect_rust_scope_own_items(body, src);
        RustCachedScopeContainer {
            map: scope.map,
            extra_uses: scope.extra_uses,
            externs: scope.externs,
            all: scope.all,
            globs,
            exhausted: scope.exhausted,
            byte_size,
            own_items,
        }
    })
}

fn push_checked_scope_container(
    parsed: &ParsedSource,
    scopes: &mut RustModScopes<'_>,
    body: Node<'_>,
    is_mod: bool,
    target_label: &str,
    budget: &mut ExtractionBudget,
) -> Result<Arc<RustCachedScopeContainer>, ClaimLockError> {
    let container = cached_rust_scope_container(parsed, body);
    if container.exhausted {
        return Err(ClaimLockError::broken_target(
            target_label,
            "target module imports exceed extraction budget",
        ));
    }
    budget.charge_visits(scope_container_entry_count(&container), target_label)?;
    budget.charge_bytes(container.byte_size, target_label)?;
    scopes
        .charged_containers
        .borrow_mut()
        .insert((body.id(), true));
    let mod_name = is_mod
        .then(|| inline_mod_name(body, parsed.source_bytes()))
        .flatten();
    scopes.push_cached_frame(Arc::clone(&container), is_mod, mod_name);
    scopes.sync_budget_and_limits(budget, target_label)?;
    Ok(container)
}

pub(super) fn build_rust_enclosing_scopes<'a>(
    parsed: &'a ParsedSource,
    sym_node: Node<'_>,
    target_label: &str,
    budget: &mut ExtractionBudget,
) -> Result<RustModScopes<'a>, ClaimLockError> {
    let imports = parsed.imports();
    let mut scopes = RustModScopes::new(&imports.rust_root.use_map, &imports.rust_root);
    scopes.parsed = Some(parsed);
    scopes.frames[0].mod_path = Some(Vec::new());
    let mut ancestors: Vec<(Node<'_>, bool)> = Vec::new();
    let mut cur = sym_node.parent();
    let mut depth = 0usize;
    while let Some(node) = cur {
        if depth > MAX_AST_DEPTH {
            return Err(ast_depth_error(target_label));
        }
        if node.kind() == "mod_item" {
            if let Some(body) = node.child_by_field_name("body") {
                ancestors.push((body, true));
            }
        } else if node.kind() == "block" && cached_rust_container_scan(parsed, node).has_scope_decls
        {
            ancestors.push((node, false));
        }
        cur = node.parent();
        depth += 1;
    }
    if ancestors.is_empty() {
        return Ok(scopes);
    }
    ancestors.reverse();
    for (body, is_mod) in ancestors {
        push_checked_scope_container(parsed, &mut scopes, body, is_mod, target_label, budget)?;
    }
    Ok(scopes)
}

pub(super) fn enter_rust_scope_node<'tree>(
    acc: &mut DepAccum<'_>,
    scopes: &mut RustModScopes<'_>,
    body: Node<'tree>,
    is_mod: bool,
    depth: usize,
    stack: &mut Vec<DepWalkEvent<'tree>>,
) -> Result<(), ClaimLockError> {
    let container = push_checked_scope_container(
        acc.parsed,
        scopes,
        body,
        is_mod,
        acc.target_label,
        acc.budget,
    )?;
    for imp in &container.all {
        acc.insert_dep(format!("import:{imp}"))?;
        for resolved in scopes.resolve_relative_imports(imp) {
            acc.insert_dep(format!("import:{resolved}"))?;
        }
        scopes.sync_budget_and_limits(acc.budget, acc.target_label)?;
    }
    stack.push(DepWalkEvent::PopRustMod);
    let start = stack.len();
    let mut bcur = body.walk();
    for child in body.children(&mut bcur) {
        if !matches!(child.kind(), "use_declaration" | "extern_crate_declaration") {
            stack.push(DepWalkEvent::Enter(child, depth + 1));
        }
    }
    stack[start..].reverse();
    Ok(())
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/treesitter/rust_scopes.rs"]
mod tests;
