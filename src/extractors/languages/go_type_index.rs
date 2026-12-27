use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Mutex;

use tree_sitter::Node;

use super::go_scope::collect_go_owner_type_params;
use super::{MAX_AST_DEPTH, NodeLocator, node_text};

pub(super) const MAX_GO_TYPE_PARAMS: usize = 64;
const MAX_GO_LITERAL_CACHE_ENTRIES: usize = 65_536;

type GoBlockTypeSpecs = HashMap<String, Vec<(usize, NodeLocator)>>;

pub(super) fn for_each_go_type_spec<'t, 's>(
    type_decl: Node<'t>,
    src: &'s [u8],
    mut f: impl FnMut(&'s str, usize, Node<'t>),
) {
    let mut stack = vec![type_decl];
    while let Some(node) = stack.pop() {
        let mut ncur = node.walk();
        for item in node.named_children(&mut ncur) {
            match item.kind() {
                "type_spec_list" => stack.push(item),
                "type_spec" | "type_alias" => {
                    if let Some(n) = item.child_by_field_name("name") {
                        let name = node_text(n, src).trim();
                        if !name.is_empty() {
                            f(name, n.end_byte(), item);
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

pub(super) fn unwrap_go_paren_and_count_ptrs_steps(mut ty: Node<'_>) -> (Node<'_>, u8, usize) {
    let (mut ptrs, mut steps) = (0u8, 0usize);
    for _ in 0..MAX_AST_DEPTH {
        match ty.kind() {
            "parenthesized_type" => {
                steps += 1;
                let mut cur = ty.walk();
                let Some(inner) = ty.named_children(&mut cur).find(|c| c.kind() != "comment")
                else {
                    break;
                };
                ty = inner;
            }
            "pointer_type" => {
                steps += 1;
                ptrs = ptrs.saturating_add(1).min(2);
                let mut cur = ty.walk();
                let Some(inner) = ty.named_children(&mut cur).find(|c| c.kind() != "comment")
                else {
                    break;
                };
                ty = inner;
            }
            _ => break,
        }
    }
    (ty, ptrs, steps)
}

pub(super) fn unwrap_go_paren_and_count_ptrs(ty: Node<'_>) -> (Node<'_>, u8) {
    let (unwrapped, ptrs, _) = unwrap_go_paren_and_count_ptrs_steps(ty);
    (unwrapped, ptrs)
}

pub(super) fn extract_go_type_app<'t, 's>(
    ty: Node<'t>,
    src: &'s [u8],
) -> Option<(&'s str, Option<Vec<Node<'t>>>)> {
    match ty.kind() {
        "type_identifier" => {
            let name = node_text(ty, src).trim();
            (!name.is_empty()).then_some((name, None))
        }
        "generic_type" => {
            let inner = ty.child_by_field_name("type")?;
            if inner.kind() != "type_identifier" {
                return None;
            }
            let name = node_text(inner, src).trim();
            if name.is_empty() {
                return None;
            }
            let targs = ty.child_by_field_name("type_arguments")?;
            let mut args = Vec::new();
            let mut cur = targs.walk();
            for (visited, arg) in targs.named_children(&mut cur).enumerate() {
                if visited >= MAX_GO_TYPE_PARAMS * 4 {
                    return None;
                }
                if arg.kind() == "comment" {
                    continue;
                }
                if args.len() >= MAX_GO_TYPE_PARAMS {
                    return None;
                }
                let node = if arg.kind() == "type_elem" {
                    let mut ecur = arg.walk();
                    let mut it = arg
                        .named_children(&mut ecur)
                        .filter(|c| c.kind() != "comment");
                    let first = it.next()?;
                    if it.next().is_some() {
                        return None;
                    }
                    first
                } else {
                    arg
                };
                args.push(node);
            }
            Some((name, Some(args)))
        }
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum GoResolvedTopKind {
    Struct,
    Container(NodeLocator),
    GenericSpec(NodeLocator),
    GenericUse(NodeLocator),
    Other,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct GoTopTypeEntry {
    pub(super) kind: GoResolvedTopKind,
    pub(super) hops: usize,
    pub(super) ptrs: u8,
}

impl GoTopTypeEntry {
    const fn other() -> Self {
        Self {
            kind: GoResolvedTopKind::Other,
            hops: 0,
            ptrs: 2,
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum GoTopEdge {
    Terminal(GoResolvedTopKind, u8),
    Next(usize, u8),
}

#[derive(Debug, Clone, Copy)]
enum GoBuildState {
    Unvisited,
    Visiting,
    Done(GoTopTypeEntry),
}

/// Bounded FIFO-evicting cache for `literal_value` struct resolution, preventing cache
/// saturation from disabling memoization on later large composite literals.
#[derive(Debug, Default)]
struct GoLiteralCache {
    map: HashMap<usize, bool>,
    order: VecDeque<usize>,
}

impl GoLiteralCache {
    fn get(&self, lv_id: usize) -> Option<bool> {
        self.map.get(&lv_id).copied()
    }

    fn insert(&mut self, lv_id: usize, is_struct: bool) {
        if let Some(slot) = self.map.get_mut(&lv_id) {
            // Re-inserting an already-cached node id (e.g. concurrent Rayon misses) updates in
            // place without duplicating `order` or evicting another entry.
            *slot = is_struct;
            return;
        }
        while self.map.len() >= MAX_GO_LITERAL_CACHE_ENTRIES {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            self.map.remove(&oldest);
        }
        self.map.insert(lv_id, is_struct);
        self.order.push_back(lv_id);
    }
}

/// Immutable O(N) file-level Go type index: top-level `type_spec`/`type_alias` graph entries,
/// non-empty block-local `type_declaration` maps, and generic owner type-parameter sets, plus a
/// purely local deterministic memo cache for `literal_value` struct resolution.
#[derive(Debug, Default)]
pub(crate) struct GoFileTypeIndex {
    entries: HashMap<String, GoTopTypeEntry>,
    block_specs: HashMap<usize, GoBlockTypeSpecs>,
    owner_type_params: HashMap<usize, HashSet<String>>,
    literal_is_struct: Mutex<GoLiteralCache>,
}

impl GoFileTypeIndex {
    pub(crate) fn build(root: Node<'_>, src: &[u8]) -> Self {
        let (names, specs) = collect_unique_top_level_specs(root, src);
        let entries = if names.is_empty() {
            HashMap::new()
        } else {
            let name_to_id: HashMap<&str, usize> = names
                .iter()
                .enumerate()
                .map(|(i, n)| (n.as_str(), i))
                .collect();
            let edges: Vec<GoTopEdge> = specs
                .iter()
                .map(|spec_opt| build_top_type_edge(*spec_opt, src, &name_to_id, &specs))
                .collect();
            let resolved = resolve_functional_graph(&edges);
            names.into_iter().zip(resolved).collect()
        };
        let (block_specs, owner_type_params) = collect_local_specs_and_type_params(root, src);
        Self {
            entries,
            block_specs,
            owner_type_params,
            literal_is_struct: Mutex::new(GoLiteralCache::default()),
        }
    }

    pub(super) fn get_cached_literal_is_struct(&self, lv_id: usize) -> Option<bool> {
        self.literal_is_struct
            .lock()
            .ok()
            .and_then(|guard| guard.get(lv_id))
    }

    pub(super) fn cache_literal_is_struct(&self, lv_id: usize, is_struct: bool) {
        if let Ok(mut guard) = self.literal_is_struct.lock() {
            guard.insert(lv_id, is_struct);
        }
    }

    pub(super) fn resolve_entry(
        &self,
        name: &str,
        max_hops: usize,
        max_ptrs: u8,
    ) -> Option<GoTopTypeEntry> {
        let entry = *self.entries.get(name)?;
        if entry.hops > max_hops || entry.ptrs > max_ptrs {
            return Some(GoTopTypeEntry::other());
        }
        Some(entry)
    }

    pub(super) fn owner_has_type_param(&self, owner: Node<'_>, name: &str) -> bool {
        self.owner_type_params
            .get(&owner.id())
            .is_some_and(|set| set.contains(name))
    }

    pub(super) fn find_block_spec<'t>(
        &self,
        scope: Node<'t>,
        name: &str,
        stop_before_byte: usize,
    ) -> Result<Option<Node<'t>>, ()> {
        let Some(specs) = self.block_specs.get(&scope.id()) else {
            return Ok(None);
        };
        let Some(list) = specs.get(name) else {
            return Ok(None);
        };
        let count = list.partition_point(|&(end_byte, _)| end_byte <= stop_before_byte);
        match count {
            0 => Ok(None),
            1 => Ok(list[0].1.resolve(scope)),
            _ => Err(()),
        }
    }
}

fn enclosing_go_block_scope(mut node: Node<'_>) -> Option<Node<'_>> {
    for _ in 0..=MAX_AST_DEPTH {
        let parent = node.parent()?;
        match parent.kind() {
            "labeled_statement" => node = parent,
            "block" | "statement_list" => return Some(parent),
            _ => return None,
        }
    }
    None
}

fn collect_local_specs_and_type_params(
    root: Node<'_>,
    src: &[u8],
) -> (
    HashMap<usize, GoBlockTypeSpecs>,
    HashMap<usize, HashSet<String>>,
) {
    let mut block_specs: HashMap<usize, GoBlockTypeSpecs> = HashMap::new();
    let mut owner_type_params: HashMap<usize, HashSet<String>> = HashMap::new();
    let mut cursor = root.walk();
    loop {
        let node = cursor.node();
        match node.kind() {
            "type_declaration" => {
                if let Some(scope) = enclosing_go_block_scope(node) {
                    for_each_go_type_spec(node, src, |name, name_end_byte, item| {
                        block_specs
                            .entry(scope.id())
                            .or_default()
                            .entry(name.to_owned())
                            .or_default()
                            .push((name_end_byte, NodeLocator::from_node(item)));
                    });
                }
            }
            "type_spec" | "type_alias" | "function_declaration" | "method_declaration" => {
                if let Ok((Some(names), _)) = collect_go_owner_type_params(node, src, usize::MAX) {
                    owner_type_params.insert(node.id(), names);
                }
            }
            _ => {}
        }
        if cursor.goto_first_child() {
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                for specs in block_specs.values_mut() {
                    for list in specs.values_mut() {
                        if list.len() > 1 {
                            list.sort_by_key(|&(end_byte, _)| end_byte);
                        }
                    }
                }
                return (block_specs, owner_type_params);
            }
        }
    }
}

fn collect_unique_top_level_specs<'t>(
    root: Node<'t>,
    src: &[u8],
) -> (Vec<String>, Vec<Option<Node<'t>>>) {
    let mut names: Vec<String> = Vec::new();
    let mut specs: Vec<Option<Node<'t>>> = Vec::new();
    let mut by_name: HashMap<&str, usize> = HashMap::new();
    let mut cur = root.walk();
    for child in root.children(&mut cur) {
        if child.kind() != "type_declaration" {
            continue;
        }
        for_each_go_type_spec(child, src, |name, _, item| {
            if let Some(&idx) = by_name.get(name) {
                specs[idx] = None;
            } else {
                let idx = names.len();
                by_name.insert(name, idx);
                names.push(name.to_owned());
                specs.push(Some(item));
            }
        });
    }
    (names, specs)
}

fn build_top_type_edge(
    spec_opt: Option<Node<'_>>,
    src: &[u8],
    name_to_id: &HashMap<&str, usize>,
    specs: &[Option<Node<'_>>],
) -> GoTopEdge {
    let Some(spec) = spec_opt else {
        return GoTopEdge::Terminal(GoResolvedTopKind::Other, 0);
    };
    if spec.child_by_field_name("type_parameters").is_some() {
        return GoTopEdge::Terminal(
            GoResolvedTopKind::GenericSpec(NodeLocator::from_node(spec)),
            0,
        );
    }
    let Some(rhs) = spec.child_by_field_name("type") else {
        return GoTopEdge::Terminal(GoResolvedTopKind::Other, 0);
    };
    let (rhs, ptrs) = unwrap_go_paren_and_count_ptrs(rhs);
    if ptrs >= 2 {
        return GoTopEdge::Terminal(GoResolvedTopKind::Other, 2);
    }
    match rhs.kind() {
        "struct_type" => GoTopEdge::Terminal(GoResolvedTopKind::Struct, ptrs),
        "slice_type" | "array_type" | "implicit_length_array_type" | "map_type" => {
            GoTopEdge::Terminal(
                GoResolvedTopKind::Container(NodeLocator::from_node(rhs)),
                ptrs,
            )
        }
        "generic_type" => GoTopEdge::Terminal(
            GoResolvedTopKind::GenericUse(NodeLocator::from_node(rhs)),
            ptrs,
        ),
        _ => {
            let Some((next_name, None)) = extract_go_type_app(rhs, src) else {
                return GoTopEdge::Terminal(GoResolvedTopKind::Other, 0);
            };
            match name_to_id.get(next_name).copied() {
                Some(target) if specs[target].is_some() => GoTopEdge::Next(target, ptrs),
                _ => GoTopEdge::Terminal(GoResolvedTopKind::Other, 0),
            }
        }
    }
}

fn resolve_functional_graph(edges: &[GoTopEdge]) -> Vec<GoTopTypeEntry> {
    let mut state = vec![GoBuildState::Unvisited; edges.len()];
    let mut path: Vec<(usize, u8)> = Vec::new();
    for start in 0..edges.len() {
        if !matches!(state[start], GoBuildState::Unvisited) {
            continue;
        }
        path.clear();
        let mut cur = start;
        let mut acc = loop {
            match state[cur] {
                GoBuildState::Done(entry) => break entry,
                GoBuildState::Visiting => break GoTopTypeEntry::other(),
                GoBuildState::Unvisited => {
                    state[cur] = GoBuildState::Visiting;
                    match edges[cur] {
                        GoTopEdge::Terminal(kind, ptrs) => {
                            let entry = GoTopTypeEntry {
                                kind: if ptrs >= 2 {
                                    GoResolvedTopKind::Other
                                } else {
                                    kind
                                },
                                hops: 1,
                                ptrs,
                            };
                            state[cur] = GoBuildState::Done(entry);
                            break entry;
                        }
                        GoTopEdge::Next(next, ptrs) => {
                            path.push((cur, ptrs));
                            cur = next;
                        }
                    }
                }
            }
        };
        for (node_idx, edge_ptrs) in path.drain(..).rev() {
            acc.hops = acc.hops.saturating_add(1);
            acc.ptrs = acc.ptrs.saturating_add(edge_ptrs).min(2);
            if acc.ptrs >= 2 {
                acc.kind = GoResolvedTopKind::Other;
            }
            state[node_idx] = GoBuildState::Done(acc);
        }
    }
    state
        .into_iter()
        .map(|s| match s {
            GoBuildState::Done(entry) => entry,
            GoBuildState::Unvisited | GoBuildState::Visiting => GoTopTypeEntry::other(),
        })
        .collect()
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/languages/go_type_index.rs"]
mod tests;
