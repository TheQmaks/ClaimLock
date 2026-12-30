use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use crate::extractors::languages::{
    CachedSymbolIndex, GoFileTypeIndex, LanguageId, NodeLocator, PyClassTimeline,
    extract_go_dot_imports, extract_imports_checked, extract_js_ts_imports_checked,
    extract_python_imports_checked, extract_python_root_wildcards, js_root_shadows_require,
};

use super::cache::{CachedImports, TreeMemoKey};
use super::deps::SubtreeDepsKey;
use super::import_lookup::{compute_import_bounds, max_dot_segments_in_multi};
use super::java_scope::{JavaTypeMembers, extract_java_package, partition_java_imports};
use super::normalize::NormFragment;
use super::rust_local_shadows::RustContainerScan;
use super::rust_scopes::{
    RustCachedScopeContainer, RustRootScopeInfo, collect_rust_root_scope_info,
};
use super::{ParsedSource, is_js_ts_language};

#[derive(Debug, Default)]
pub(super) struct OversizedShared {
    pub(super) slices: HashSet<(usize, usize)>,
    pub(super) nodes: HashSet<usize>,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct SharedMemoIdentity {
    primary_id: usize,
    inherited_value_id: Option<usize>,
    go_type_id: Option<usize>,
    go_iota_index: Option<usize>,
    ts_enum_base_id: Option<usize>,
    ts_enum_offset: Option<usize>,
    prefix_slice_keys: [(usize, usize); 2],
    inline_prefix_slice_key: (usize, usize),
}

const fn is_external_locator(primary: NodeLocator, loc: NodeLocator) -> bool {
    loc.node_id() != primary.node_id()
        && (loc.start_byte() < primary.start_byte() || loc.end_byte() > primary.end_byte())
}

pub(super) fn compute_oversized_shared(
    symbol_index: &CachedSymbolIndex,
    max_fanout_bytes: usize,
) -> OversizedShared {
    let mut seen_slices: HashSet<(SharedMemoIdentity, (usize, usize))> = HashSet::new();
    let mut slice_counts: HashMap<(usize, usize), (usize, &[NodeLocator])> = HashMap::new();
    let mut seen_nodes: HashSet<(SharedMemoIdentity, usize)> = HashSet::new();
    let mut node_counts: HashMap<usize, (usize, usize)> = HashMap::new();

    for m in symbol_index.iter_matches() {
        let primary = m.primary_node();
        let outer_key = m.outer_prefix_slice_key();
        let prefix_key = m.prefix_slice_key();
        let memo_id = SharedMemoIdentity {
            primary_id: primary.node_id(),
            inherited_value_id: m
                .value_locator()
                .filter(|&loc| is_external_locator(primary, loc))
                .map(NodeLocator::node_id),
            go_type_id: m.go_type_locator().map(NodeLocator::node_id),
            go_iota_index: m.go_iota_index(),
            ts_enum_base_id: m.ts_enum_base_locator().map(NodeLocator::node_id),
            ts_enum_offset: m.ts_enum_offset(),
            prefix_slice_keys: [outer_key, prefix_key],
            inline_prefix_slice_key: m.inline_prefix_slice_key(),
        };
        for (key, locs) in [
            (outer_key, m.outer_prefix_locators()),
            (prefix_key, m.prefix_locators()),
        ] {
            if key.1 > 0 && seen_slices.insert((memo_id, key)) {
                slice_counts
                    .entry(key)
                    .and_modify(|(c, _)| *c = c.saturating_add(1))
                    .or_insert((1, locs));
            }
        }
        for loc in [
            m.go_type_locator(),
            m.value_locator(),
            m.ts_enum_base_locator(),
        ]
        .into_iter()
        .flatten()
        {
            if is_external_locator(primary, loc) && seen_nodes.insert((memo_id, loc.node_id())) {
                let byte_len = loc.byte_len();
                node_counts
                    .entry(loc.node_id())
                    .and_modify(|(c, _)| *c = c.saturating_add(1))
                    .or_insert((1, byte_len));
            }
        }
    }

    let slices = slice_counts
        .into_iter()
        .filter_map(|(key, (count, locs))| {
            if count <= 1 {
                return None;
            }
            let total_bytes = locs
                .iter()
                .fold(0usize, |acc, loc| acc.saturating_add(loc.byte_len()));
            (total_bytes.saturating_mul(count) > max_fanout_bytes).then_some(key)
        })
        .collect();
    let nodes = node_counts
        .into_iter()
        .filter_map(|(id, (count, len))| {
            (count > 1 && len.saturating_mul(count) > max_fanout_bytes).then_some(id)
        })
        .collect();
    OversizedShared { slices, nodes }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct SubtreeNormKey {
    pub(super) node_id: usize,
    pub(super) signature_mode: bool,
    pub(super) track_iota: bool,
}

#[derive(Debug, Default)]
pub(super) struct SubtreeCaches {
    pub(super) norm: HashMap<SubtreeNormKey, Arc<NormFragment>>,
    pub(super) snapshot: HashMap<usize, Arc<str>>,
    pub(super) deps: HashMap<SubtreeDepsKey, Arc<BTreeSet<String>>>,
    pub(super) unfiltered_deps: HashMap<TreeMemoKey, Arc<str>>,
    pub(super) prefix_slice_errors: HashMap<(usize, usize), bool>,
    pub(super) java_record_components: HashMap<usize, Option<Arc<HashSet<String>>>>,
    pub(super) java_type_params: HashMap<usize, Option<Arc<HashSet<String>>>>,
    pub(super) java_type_members: HashMap<usize, Arc<JavaTypeMembers>>,
    pub(super) java_callable_params: HashMap<usize, Arc<str>>,
    pub(super) rust_scope_containers: HashMap<usize, Arc<RustCachedScopeContainer>>,
    pub(super) rust_container_scans: HashMap<usize, Arc<RustContainerScan>>,
    pub(super) js_enum_members: HashMap<usize, Arc<HashSet<String>>>,
    pub(super) js_type_params: HashMap<usize, Option<Arc<HashSet<String>>>>,
    pub(super) py_class_timelines: HashMap<usize, Arc<PyClassTimeline>>,
}

impl ParsedSource {
    pub(super) fn build_cached_imports(&self) -> CachedImports {
        let (mut map, all, mut exhausted);
        let mut py_multi_imports = BTreeMap::new();
        let (js_multi_imports, js_type_imports, js_root_type_shadowed, js_root_value_shadowed) =
            if is_js_ts_language(self.lang_id()) {
                let js = extract_js_ts_imports_checked(self.root_node(), self.source_bytes());
                (map, all, exhausted) = (js.map, js.all, js.exhausted);
                (
                    js.multi_map,
                    js.type_map,
                    js.type_shadowed,
                    js.value_shadowed,
                )
            } else if self.lang_id() == LanguageId::Python {
                let py = extract_python_imports_checked(self.root_node(), self.source_bytes());
                (map, all, exhausted) = (py.map, py.all, py.exhausted);
                py_multi_imports = py.multi_map;
                Default::default()
            } else {
                (map, all, exhausted) =
                    extract_imports_checked(self.lang_id(), self.root_node(), self.source_bytes());
                Default::default()
            };
        let rust_root = if self.lang_id() == LanguageId::Rust {
            let (info, root_exhausted) =
                collect_rust_root_scope_info(self.root_node(), self.source_bytes());
            exhausted |= root_exhausted;
            info
        } else {
            RustRootScopeInfo::default()
        };
        let wildcard_imports = match self.lang_id() {
            LanguageId::Go => extract_go_dot_imports(self.root_node(), self.source_bytes()),
            LanguageId::Python => {
                extract_python_root_wildcards(self.root_node(), self.source_bytes())
            }
            _ => Vec::new(),
        };
        let (java_type_imports, java_static_imports, java_wildcards, java_package) =
            if self.lang_id() == LanguageId::Java {
                let p = partition_java_imports(&all, &mut map);
                let (pkg, pkg_exhausted) =
                    extract_java_package(self.root_node(), self.source_bytes());
                exhausted |= pkg_exhausted;
                (p.types, p.statics, p.wildcards, pkg)
            } else {
                (BTreeMap::new(), BTreeMap::new(), Vec::new(), None)
            };
        let js_root_shadows_require = is_js_ts_language(self.lang_id())
            && js_root_shadows_require(self.root_node(), self.source_bytes());
        let (max_key_bytes, base_dot_segments) = compute_import_bounds(&map);
        let max_dot_segments = base_dot_segments.max(max_dot_segments_in_multi(&py_multi_imports));
        CachedImports {
            map,
            all,
            max_key_bytes,
            max_dot_segments,
            rust_root,
            wildcard_imports,
            java_type_imports,
            java_static_imports,
            java_wildcards,
            java_package,
            js_type_imports,
            js_multi_imports,
            js_root_type_shadowed,
            js_root_value_shadowed,
            js_root_shadows_require,
            py_multi_imports,
            exhausted,
        }
    }

    pub(super) fn go_type_index(&self) -> Option<Arc<GoFileTypeIndex>> {
        if self.lang_id() != LanguageId::Go {
            return None;
        }
        self.go_type_index_cell()
            .get_or_init(|| {
                Some(Arc::new(GoFileTypeIndex::build(
                    self.root_node(),
                    self.source_bytes(),
                )))
            })
            .clone()
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/treesitter/scope_caches.rs"]
mod tests;
