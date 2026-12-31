use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use tree_sitter::Node;

use crate::errors::ClaimLockError;
use crate::extractors::MAX_EXTRACTED_MEMO_ENTRIES;
use crate::extractors::languages::{
    CachedSymbolIndex, CachedSymbolMatch, GoFileTypeIndex, LanguageId, LanguageSpec, NodeLocator,
    PyClassTimeline, SymbolMatch, build_cached_symbol_index, collect_go_cgo_preamble_comment_ids,
    get_language_spec, locators_have_error,
};
use crate::models::{CompactEvidence, SliceKind};

use super::deps::SubtreeDepsKey;
use super::import_guard::detect_top_level_import_parse_error;
use super::import_lookup::ImportLookup;
use super::is_js_ts_language;
use super::java_patterns::JavaKeywordOffsets;
use super::java_scope::{JavaTypeMembers, collect_java_top_level_types};
use super::normalize::NormFragment;
use super::rust_local_shadows::RustContainerScan;
use super::rust_scopes::{RustCachedScopeContainer, RustRootScopeInfo};
pub(super) use super::scope_caches::SubtreeNormKey;
use super::scope_caches::{OversizedShared, SubtreeCaches, compute_oversized_shared};

pub(super) const MAX_AST_NODE_VISITS_PER_EXTRACTION: usize = 2_000_000;
pub(super) const MAX_TREE_MATERIALIZED_BYTES_PER_EXTRACTION: usize = 64 * 1024 * 1024;
pub(super) const MAX_SHARED_SUBTREE_FANOUT_BYTES: usize = 64 * 1024 * 1024;
const AST_VISIT_BUDGET_MULTIPLIER: usize = 8;
const MATERIALIZED_BYTES_BUDGET_MULTIPLIER: usize = 32;
const MAX_SUBTREE_MEMO_ENTRIES: usize = 4_096;

#[derive(Debug)]
pub(super) struct CachedImports {
    pub(super) map: BTreeMap<String, String>,
    pub(super) all: BTreeSet<String>,
    pub(super) max_key_bytes: usize,
    pub(super) max_dot_segments: usize,
    pub(super) rust_root: RustRootScopeInfo,
    pub(super) wildcard_imports: Vec<String>,
    pub(super) java_type_imports: BTreeMap<String, String>,
    pub(super) java_static_imports: BTreeMap<String, Vec<String>>,
    pub(super) java_wildcards: Vec<(String, bool)>,
    pub(super) java_package: Option<String>,
    pub(super) js_type_imports: BTreeMap<String, String>,
    pub(super) js_multi_imports: BTreeMap<String, Vec<String>>,
    pub(super) js_root_type_shadowed: HashSet<String>,
    pub(super) js_root_value_shadowed: HashSet<String>,
    pub(super) js_root_shadows_require: bool,
    pub(super) py_multi_imports: BTreeMap<String, BTreeSet<String>>,
    pub(super) exhausted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) enum TreeMemoKey {
    WholeFile(SliceKind),
    FilteredDeps {
        base_key: Box<Self>,
        filter_key: String,
        slice_kind: SliceKind,
    },
    Value {
        value_node_id: usize,
        go_iota_index: Option<usize>,
    },
    TsEnumImplicitValue {
        base_node_id: Option<usize>,
        offset: usize,
    },
    Symbol {
        node_id: usize,
        inherited_value_node_id: Option<usize>,
        inherited_go_type_node_id: Option<usize>,
        go_iota_index: Option<usize>,
        ts_enum_base_node_id: Option<usize>,
        ts_enum_offset: Option<usize>,
        prefix_node_ids: Vec<usize>,
        inline_prefix_node_ids: Vec<usize>,
        slice_kind: SliceKind,
    },
}

impl TreeMemoKey {
    pub(super) fn for_symbol(
        lang_id: LanguageId,
        sym: &SymbolMatch<'_>,
        slice_kind: SliceKind,
    ) -> Option<Self> {
        if slice_kind == SliceKind::Value {
            if let Some(n) = sym.value_node {
                return Some(Self::Value {
                    value_node_id: n.id(),
                    go_iota_index: sym.go_iota_index,
                });
            }
            return sym.ts_enum_offset.map(|offset| Self::TsEnumImplicitValue {
                base_node_id: sym.ts_enum_base_node.map(|n| n.id()),
                offset,
            });
        }
        let is_go_const = lang_id == LanguageId::Go && sym.node.kind() == "const_spec";
        let inherited_go_type_node_id = (is_go_const
            && sym.node.child_by_field_name("type").is_none())
        .then_some(sym.go_type_node.map(|n| n.id()))
        .flatten();
        let inherited_value_node_id = (is_go_const
            && sym.node.child_by_field_name("value").is_none())
        .then_some(sym.value_node.map(|n| n.id()))
        .flatten();
        let prefix_node_ids: Vec<usize> = sym.prefix_nodes.iter().map(Node::id).collect();
        let (go_iota_index, ts_enum_offset, inline_prefix_node_ids) =
            if slice_kind == SliceKind::Deps {
                (None, None, Vec::new())
            } else {
                (
                    sym.go_iota_index,
                    sym.ts_enum_offset,
                    sym.inline_prefix_nodes.iter().map(Node::id).collect(),
                )
            };
        Some(Self::Symbol {
            node_id: sym.node.id(),
            inherited_value_node_id,
            inherited_go_type_node_id,
            go_iota_index,
            ts_enum_base_node_id: sym.ts_enum_base_node.map(|n| n.id()),
            ts_enum_offset,
            prefix_node_ids,
            inline_prefix_node_ids,
            slice_kind,
        })
    }
}

/// Deterministic per-extraction AST visit and materialized-byte budget derived solely from the
/// extracted slice's own nodes, ensuring extraction results never depend on other claims or order.
#[derive(Debug)]
pub(super) struct ExtractionBudget {
    max_visits: usize,
    max_bytes: usize,
    visits: usize,
    bytes: usize,
}

impl ExtractionBudget {
    pub(super) fn for_node(node: Node<'_>) -> Self {
        Self::from_totals(node.descendant_count(), node.byte_range().len())
    }

    pub(super) fn for_symbol(sym: &SymbolMatch<'_>) -> Self {
        let mut own_nodes = sym.node.descendant_count();
        let mut own_bytes = sym.node.byte_range().len();
        for &n in sym.prefix_nodes.iter().chain(&sym.inline_prefix_nodes) {
            own_nodes = own_nodes.saturating_add(n.descendant_count());
            own_bytes = own_bytes.saturating_add(n.byte_range().len());
        }
        for n in [sym.go_type_node, sym.value_node, sym.ts_enum_base_node]
            .into_iter()
            .flatten()
        {
            own_nodes = own_nodes.saturating_add(n.descendant_count());
            own_bytes = own_bytes.saturating_add(n.byte_range().len());
        }
        Self::from_totals(own_nodes, own_bytes)
    }

    fn from_totals(own_nodes: usize, own_bytes: usize) -> Self {
        Self {
            max_visits: MAX_AST_NODE_VISITS_PER_EXTRACTION
                .max(own_nodes.saturating_mul(AST_VISIT_BUDGET_MULTIPLIER)),
            max_bytes: MAX_TREE_MATERIALIZED_BYTES_PER_EXTRACTION
                .max(own_bytes.saturating_mul(MATERIALIZED_BYTES_BUDGET_MULTIPLIER)),
            visits: 0,
            bytes: 0,
        }
    }

    #[cfg(test)]
    pub(super) const fn with_limits(max_visits: usize, max_bytes: usize) -> Self {
        Self {
            max_visits,
            max_bytes,
            visits: 0,
            bytes: 0,
        }
    }

    #[cfg(test)]
    pub(super) const fn visits(&self) -> usize {
        self.visits
    }

    pub(super) fn charge_visits(
        &mut self,
        visits: usize,
        target_label: &str,
    ) -> Result<(), ClaimLockError> {
        self.visits = self.visits.saturating_add(visits);
        if self.visits > self.max_visits {
            return Err(ClaimLockError::broken_target(
                target_label,
                format!(
                    "AST extraction exceeds maximum of {} node visits",
                    self.max_visits
                ),
            ));
        }
        Ok(())
    }

    pub(super) fn charge_bytes(
        &mut self,
        bytes: usize,
        target_label: &str,
    ) -> Result<(), ClaimLockError> {
        self.bytes = self.bytes.saturating_add(bytes);
        if self.bytes > self.max_bytes {
            return Err(ClaimLockError::broken_target(
                target_label,
                format!(
                    "AST extraction exceeds maximum of {} materialized bytes",
                    self.max_bytes
                ),
            ));
        }
        Ok(())
    }
}

pub(super) struct AstVisitCharger<'a> {
    pub(super) budget: Option<&'a mut ExtractionBudget>,
    target_label: &'a str,
}

impl<'a> AstVisitCharger<'a> {
    pub(super) const fn new(
        budget: Option<&'a mut ExtractionBudget>,
        target_label: &'a str,
    ) -> Self {
        Self {
            budget,
            target_label,
        }
    }

    pub(super) fn tick(&mut self) -> Result<(), ClaimLockError> {
        if let Some(budget) = self.budget.as_deref_mut() {
            budget.charge_visits(1, self.target_label)?;
        }
        Ok(())
    }
}

/// Parsed tree-sitter source file with lazy indexes, shared-subtree memoization, and
/// deterministic shared-subtree fanout bounds.
#[derive(Debug)]
pub(crate) struct ParsedSource {
    lang_id: LanguageId,
    source: String,
    tree: tree_sitter::Tree,
    symbol_index: OnceLock<CachedSymbolIndex>,
    imports: OnceLock<CachedImports>,
    go_cgo_comments: OnceLock<HashSet<usize>>,
    java_top_level_types: OnceLock<HashSet<String>>,
    java_keyword_offsets: OnceLock<JavaKeywordOffsets>,
    has_import_parse_error: OnceLock<bool>,
    oversized_shared: OnceLock<OversizedShared>,
    go_type_index: OnceLock<Option<Arc<GoFileTypeIndex>>>,
    pub(super) extracted_memo: Mutex<HashMap<TreeMemoKey, CompactEvidence>>,
    subtree_caches: OnceLock<Box<Mutex<SubtreeCaches>>>,
}

impl ParsedSource {
    pub(crate) fn new(lang_id: LanguageId, source: String, tree: tree_sitter::Tree) -> Self {
        Self {
            lang_id,
            source,
            tree,
            symbol_index: OnceLock::new(),
            imports: OnceLock::new(),
            go_cgo_comments: OnceLock::new(),
            java_top_level_types: OnceLock::new(),
            java_keyword_offsets: OnceLock::new(),
            has_import_parse_error: OnceLock::new(),
            oversized_shared: OnceLock::new(),
            go_type_index: OnceLock::new(),
            extracted_memo: Mutex::new(HashMap::new()),
            subtree_caches: OnceLock::new(),
        }
    }

    pub(super) fn check_cached_shared_subtree_fanout(
        &self,
        m: &CachedSymbolMatch,
        slice_kind: SliceKind,
        target_label: &str,
    ) -> Result<(), ClaimLockError> {
        let mut prefix_keys = Vec::new();
        if slice_kind != SliceKind::Value {
            prefix_keys.extend(
                [m.outer_prefix_slice_key(), m.prefix_slice_key()]
                    .into_iter()
                    .filter(|k| k.1 > 0),
            );
        }
        let primary = m.primary_node();
        let inherited_ids: Vec<usize> = [
            m.go_type_locator(),
            m.value_locator(),
            m.ts_enum_base_locator(),
        ]
        .into_iter()
        .flatten()
        .filter(|loc| {
            loc.node_id() != primary.node_id()
                && (loc.start_byte() < primary.start_byte() || loc.end_byte() > primary.end_byte())
        })
        .map(NodeLocator::node_id)
        .collect();
        if prefix_keys.is_empty() && inherited_ids.is_empty() {
            return Ok(());
        }
        let oversized = self.oversized_shared_subtrees();
        if prefix_keys.iter().any(|k| oversized.slices.contains(k))
            || inherited_ids.iter().any(|id| oversized.nodes.contains(id))
        {
            return Err(ClaimLockError::broken_target(
                target_label,
                format!(
                    "shared AST subtree expansion exceeds maximum fanout budget of {MAX_SHARED_SUBTREE_FANOUT_BYTES} bytes"
                ),
            ));
        }
        Ok(())
    }

    fn oversized_shared_subtrees(&self) -> &OversizedShared {
        self.oversized_shared.get_or_init(|| {
            compute_oversized_shared(self.symbol_index(), MAX_SHARED_SUBTREE_FANOUT_BYTES)
        })
    }

    pub(super) fn prefix_slice_has_error(&self, key: (usize, usize), locs: &[NodeLocator]) -> bool {
        let root = self.root_node();
        if key.1 == 0 || !root.has_error() {
            return false;
        }
        self.get_or_insert_cached(
            |c| &mut c.prefix_slice_errors,
            key,
            || locators_have_error(root, locs),
        )
    }

    pub(super) const fn go_type_index_cell(&self) -> &OnceLock<Option<Arc<GoFileTypeIndex>>> {
        &self.go_type_index
    }

    pub(super) fn lock_subtrees(&self) -> MutexGuard<'_, SubtreeCaches> {
        self.subtree_caches
            .get_or_init(|| Box::new(Mutex::new(SubtreeCaches::default())))
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn get_memo(&self, key: &TreeMemoKey) -> Option<CompactEvidence> {
        self.extracted_memo
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(key)
            .cloned()
    }

    pub(super) fn insert_memo(&self, key: TreeMemoKey, ev: CompactEvidence) {
        let mut guard = self
            .extracted_memo
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if guard.len() < MAX_EXTRACTED_MEMO_ENTRIES {
            guard.insert(key, ev);
        }
    }

    fn get_subtree_cached<K: Eq + std::hash::Hash, V: Clone>(
        &self,
        select: impl Fn(&SubtreeCaches) -> &HashMap<K, V>,
        key: &K,
    ) -> Option<V> {
        select(&self.lock_subtrees()).get(key).cloned()
    }

    fn insert_subtree_cached<K: Eq + std::hash::Hash, V>(
        &self,
        select: impl Fn(&mut SubtreeCaches) -> &mut HashMap<K, V>,
        key: K,
        val: V,
    ) {
        let mut guard = self.lock_subtrees();
        let map = select(&mut guard);
        if map.len() < MAX_SUBTREE_MEMO_ENTRIES {
            map.insert(key, val);
        }
    }

    pub(super) fn get_subtree_norm(&self, key: SubtreeNormKey) -> Option<Arc<NormFragment>> {
        self.get_subtree_cached(|c| &c.norm, &key)
    }
    pub(super) fn insert_subtree_norm(&self, key: SubtreeNormKey, frag: Arc<NormFragment>) {
        self.insert_subtree_cached(|c| &mut c.norm, key, frag);
    }
    pub(super) fn get_subtree_snapshot(&self, node_id: usize) -> Option<Arc<str>> {
        self.get_subtree_cached(|c| &c.snapshot, &node_id)
    }
    pub(super) fn insert_subtree_snapshot(&self, node_id: usize, text: Arc<str>) {
        self.insert_subtree_cached(|c| &mut c.snapshot, node_id, text);
    }
    pub(super) fn get_subtree_deps(&self, key: SubtreeDepsKey) -> Option<Arc<BTreeSet<String>>> {
        self.get_subtree_cached(|c| &c.deps, &key)
    }
    pub(super) fn insert_subtree_deps(&self, key: SubtreeDepsKey, deps: Arc<BTreeSet<String>>) {
        self.insert_subtree_cached(|c| &mut c.deps, key, deps);
    }
    pub(super) fn get_unfiltered_deps(&self, key: &TreeMemoKey) -> Option<Arc<str>> {
        self.get_subtree_cached(|c| &c.unfiltered_deps, key)
    }
    pub(super) fn insert_unfiltered_deps(&self, key: TreeMemoKey, deps: Arc<str>) {
        self.insert_subtree_cached(|c| &mut c.unfiltered_deps, key, deps);
    }

    fn get_or_insert_cached<K: Eq + std::hash::Hash, V: Clone>(
        &self,
        select: impl Fn(&mut SubtreeCaches) -> &mut HashMap<K, V>,
        key: K,
        compute: impl FnOnce() -> V,
    ) -> V {
        if let Some(hit) = select(&mut self.lock_subtrees()).get(&key) {
            return hit.clone();
        }
        let built = compute();
        let mut guard = self.lock_subtrees();
        let map = select(&mut guard);
        if let Some(existing) = map.get(&key) {
            return existing.clone();
        }
        if map.len() < MAX_SUBTREE_MEMO_ENTRIES {
            map.insert(key, built.clone());
        }
        built
    }

    pub(super) fn get_or_insert_java_record_components(
        &self,
        node_id: usize,
        compute: impl FnOnce() -> Option<HashSet<String>>,
    ) -> Option<Arc<HashSet<String>>> {
        self.get_or_insert_cached(
            |c| &mut c.java_record_components,
            node_id,
            || compute().map(Arc::new),
        )
    }
    pub(super) fn get_or_insert_java_type_params(
        &self,
        node_id: usize,
        compute: impl FnOnce() -> Option<HashSet<String>>,
    ) -> Option<Arc<HashSet<String>>> {
        self.get_or_insert_cached(
            |c| &mut c.java_type_params,
            node_id,
            || compute().map(Arc::new),
        )
    }
    pub(super) fn get_or_insert_java_type_members(
        &self,
        node_id: usize,
        compute: impl FnOnce() -> JavaTypeMembers,
    ) -> Arc<JavaTypeMembers> {
        self.get_or_insert_cached(
            |c| &mut c.java_type_members,
            node_id,
            || Arc::new(compute()),
        )
    }
    pub(super) fn get_or_insert_java_callable_params(
        &self,
        params_id: usize,
        compute: impl FnOnce() -> String,
    ) -> Arc<str> {
        self.get_or_insert_cached(
            |c| &mut c.java_callable_params,
            params_id,
            || Arc::<str>::from(compute()),
        )
    }
    pub(super) fn get_or_insert_rust_scope_container(
        &self,
        node_id: usize,
        compute: impl FnOnce() -> RustCachedScopeContainer,
    ) -> Arc<RustCachedScopeContainer> {
        self.get_or_insert_cached(
            |c| &mut c.rust_scope_containers,
            node_id,
            || Arc::new(compute()),
        )
    }
    pub(super) fn get_or_insert_rust_container_scan(
        &self,
        node_id: usize,
        compute: impl FnOnce() -> RustContainerScan,
    ) -> Arc<RustContainerScan> {
        self.get_or_insert_cached(
            |c| &mut c.rust_container_scans,
            node_id,
            || Arc::new(compute()),
        )
    }
    pub(super) fn get_or_insert_js_enum_members(
        &self,
        node_id: usize,
        compute: impl FnOnce() -> HashSet<String>,
    ) -> Arc<HashSet<String>> {
        self.get_or_insert_cached(|c| &mut c.js_enum_members, node_id, || Arc::new(compute()))
    }
    pub(super) fn get_or_insert_js_type_params(
        &self,
        node_id: usize,
        compute: impl FnOnce() -> Option<HashSet<String>>,
    ) -> Option<Arc<HashSet<String>>> {
        self.get_or_insert_cached(
            |c| &mut c.js_type_params,
            node_id,
            || compute().map(Arc::new),
        )
    }
    pub(super) fn get_or_insert_py_class_timeline(
        &self,
        node_id: usize,
        compute: impl FnOnce() -> PyClassTimeline,
    ) -> Arc<PyClassTimeline> {
        self.get_or_insert_cached(
            |c| &mut c.py_class_timelines,
            node_id,
            || Arc::new(compute()),
        )
    }

    pub(super) fn java_top_level_types(&self) -> &HashSet<String> {
        self.java_top_level_types
            .get_or_init(|| collect_java_top_level_types(self.root_node(), self.source_bytes()))
    }
    pub(super) fn java_keyword_offsets(&self) -> &JavaKeywordOffsets {
        self.java_keyword_offsets
            .get_or_init(JavaKeywordOffsets::default)
    }

    pub(super) const fn lang_id(&self) -> LanguageId {
        self.lang_id
    }

    pub(super) const fn spec(&self) -> LanguageSpec {
        get_language_spec(self.lang_id)
    }

    pub(super) fn source(&self) -> &str {
        &self.source
    }

    pub(super) fn source_bytes(&self) -> &[u8] {
        self.source.as_bytes()
    }

    pub(super) fn root_node(&self) -> Node<'_> {
        self.tree.root_node()
    }

    pub(super) fn symbol_index(&self) -> &CachedSymbolIndex {
        self.symbol_index.get_or_init(|| {
            build_cached_symbol_index(self.lang_id, self.root_node(), self.source_bytes())
        })
    }

    pub(super) fn imports(&self) -> &CachedImports {
        self.imports.get_or_init(|| self.build_cached_imports())
    }

    pub(super) fn wildcard_imports(&self) -> &[String] {
        &self.imports().wildcard_imports
    }

    pub(super) fn import_lookup(&self) -> ImportLookup<'_> {
        let imports = self.imports();
        let lookup = ImportLookup::from_parts(
            &imports.map,
            imports.max_key_bytes,
            imports.max_dot_segments,
        );
        if is_js_ts_language(self.lang_id) {
            lookup
                .with_js_types(
                    &imports.js_type_imports,
                    &imports.js_root_type_shadowed,
                    &imports.js_root_value_shadowed,
                )
                .with_js_multi(&imports.js_multi_imports)
        } else if self.lang_id == LanguageId::Python {
            lookup.with_py_multi(&imports.py_multi_imports)
        } else {
            lookup
        }
    }

    pub(super) fn java_type_imports(&self) -> &BTreeMap<String, String> {
        &self.imports().java_type_imports
    }
    pub(super) fn java_static_imports(&self) -> &BTreeMap<String, Vec<String>> {
        &self.imports().java_static_imports
    }
    pub(super) fn java_wildcards(&self) -> &[(String, bool)] {
        &self.imports().java_wildcards
    }
    pub(super) fn java_package(&self) -> Option<&str> {
        self.imports().java_package.as_deref()
    }
    pub(super) fn js_root_shadows_require(&self) -> bool {
        self.imports().js_root_shadows_require
    }

    pub(super) fn go_cgo_comments(&self) -> Option<&HashSet<usize>> {
        (self.lang_id == LanguageId::Go).then(|| {
            self.go_cgo_comments.get_or_init(|| {
                collect_go_cgo_preamble_comment_ids(self.root_node(), self.source_bytes())
            })
        })
    }

    pub(super) fn has_import_parse_error(&self) -> bool {
        *self.has_import_parse_error.get_or_init(|| {
            detect_top_level_import_parse_error(self.lang_id, self.root_node(), self.source_bytes())
        })
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/treesitter/cache.rs"]
mod tests;
