use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};

use tree_sitter::{Node, TreeCursor};

#[derive(Debug, Clone)]
pub(crate) struct SymbolMatch<'tree> {
    pub(crate) node: Node<'tree>,
    /// Block-level prefixes placed on preceding lines (e.g. `@decorator`, `#[attr]`).
    pub(crate) prefix_nodes: Vec<Node<'tree>>,
    /// Same-line modifier tokens preceding the declaration (e.g. `export`, `default`, `const`).
    pub(crate) inline_prefix_nodes: Vec<Node<'tree>>,
    pub(crate) prefix_slice_keys: [(usize, usize); 2],
    pub(crate) inline_prefix_slice_key: (usize, usize),
    pub(crate) value_node: Option<Node<'tree>>,
    /// Go `const_declaration` spec index when `value_node` references `iota`.
    pub(crate) go_iota_index: Option<usize>,
    /// Inherited type node for Go implicit `const` continuations (`const ( A T = iota; B )`).
    pub(crate) go_type_node: Option<Node<'tree>>,
    /// Preceding explicit value node for auto-incremented TypeScript `enum` members.
    pub(crate) ts_enum_base_node: Option<Node<'tree>>,
    /// Auto-increment offset (from 0 or `ts_enum_base_node`) for implicit TS `enum` members.
    pub(crate) ts_enum_offset: Option<usize>,
}

/// Owned, lifetime-free handle for caching `Node<'tree>` references alongside a `Tree`
/// without `unsafe` self-referential borrows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NodeLocator {
    start_byte: usize,
    end_byte: usize,
    node_id: usize,
}

impl NodeLocator {
    pub(crate) fn from_node(node: Node<'_>) -> Self {
        Self {
            start_byte: node.start_byte(),
            end_byte: node.end_byte(),
            node_id: node.id(),
        }
    }

    pub(crate) const fn node_id(self) -> usize {
        self.node_id
    }

    pub(crate) const fn byte_len(self) -> usize {
        self.end_byte.saturating_sub(self.start_byte)
    }

    pub(crate) const fn start_byte(self) -> usize {
        self.start_byte
    }

    pub(crate) const fn end_byte(self) -> usize {
        self.end_byte
    }

    pub(crate) fn resolve(self, root: Node<'_>) -> Option<Node<'_>> {
        let mut cur = root.descendant_for_byte_range(self.start_byte, self.end_byte)?;
        loop {
            if cur.id() == self.node_id {
                return Some(cur);
            }
            cur = cur.parent()?;
        }
    }
}

pub(super) fn empty_locators() -> Arc<[NodeLocator]> {
    static EMPTY: OnceLock<Arc<[NodeLocator]>> = OnceLock::new();
    Arc::clone(EMPTY.get_or_init(|| Arc::from([])))
}

pub(super) fn cache_nodes(nodes: &[Node<'_>]) -> Arc<[NodeLocator]> {
    if nodes.is_empty() {
        empty_locators()
    } else {
        nodes.iter().copied().map(NodeLocator::from_node).collect()
    }
}

fn slice_key(locs: &Arc<[NodeLocator]>) -> (usize, usize) {
    if locs.is_empty() {
        (0, 0)
    } else {
        (Arc::as_ptr(locs).cast::<NodeLocator>() as usize, locs.len())
    }
}

fn advance_cursor_to_locator<'tree>(
    cursor: &mut TreeCursor<'tree>,
    loc: NodeLocator,
) -> Option<Node<'tree>> {
    while cursor.node().end_byte() <= loc.start_byte {
        if cursor.goto_next_sibling() {
            continue;
        }
        loop {
            if !cursor.goto_parent() {
                return None;
            }
            if cursor.node().end_byte() > loc.start_byte {
                return None;
            }
            if cursor.goto_next_sibling() {
                break;
            }
        }
    }
    loop {
        let cur = cursor.node();
        if cur.id() == loc.node_id {
            return Some(cur);
        }
        if loc.start_byte == loc.end_byte
            || loc.start_byte < cur.start_byte()
            || loc.end_byte > cur.end_byte()
        {
            return None;
        }
        cursor.goto_first_child_for_byte(loc.start_byte)?;
    }
}

fn resolve_locators_linear<'tree>(
    root: Node<'tree>,
    locs: &[NodeLocator],
    out: &mut Vec<Node<'tree>>,
) -> Option<()> {
    if locs.len() <= 4 {
        for &loc in locs {
            out.push(loc.resolve(root)?);
        }
        return Some(());
    }
    let mut cursor = root.walk();
    for &loc in locs {
        if let Some(node) = advance_cursor_to_locator(&mut cursor, loc) {
            out.push(node);
        } else {
            out.push(loc.resolve(root)?);
            cursor.reset(root);
        }
    }
    Some(())
}

/// Checks whether any locator in `locs` resolves to a node containing a syntax error in O(N).
pub(crate) fn locators_have_error(root: Node<'_>, locs: &[NodeLocator]) -> bool {
    if !root.has_error() || locs.is_empty() {
        return false;
    }
    if locs.len() <= 4 {
        return locs
            .iter()
            .any(|loc| loc.resolve(root).is_some_and(|n| n.has_error()));
    }
    let mut cursor = root.walk();
    for &loc in locs {
        let resolved = if let Some(node) = advance_cursor_to_locator(&mut cursor, loc) {
            Some(node)
        } else {
            cursor.reset(root);
            loc.resolve(root)
        };
        if resolved.is_some_and(|n| n.has_error()) {
            return true;
        }
    }
    false
}

#[derive(Debug, Clone)]
pub(crate) struct CachedSymbolMatch {
    node: NodeLocator,
    pub(super) outer_prefix_nodes: Arc<[NodeLocator]>,
    pub(super) prefix_nodes: Arc<[NodeLocator]>,
    pub(super) inline_prefix_nodes: Arc<[NodeLocator]>,
    value_node: Option<NodeLocator>,
    go_iota_index: Option<usize>,
    go_type_node: Option<NodeLocator>,
    ts_enum_base: Option<NodeLocator>,
    ts_enum_offset: Option<usize>,
}

impl CachedSymbolMatch {
    pub(crate) fn new(node: Node<'_>, value_node: Option<Node<'_>>) -> Self {
        Self::with_cached_prefixes(node, empty_locators(), empty_locators(), value_node)
    }

    pub(super) fn with_prefix(
        node: Node<'_>,
        prefix_nodes: &[Node<'_>],
        value_node: Option<Node<'_>>,
    ) -> Self {
        Self::with_cached_prefixes(
            node,
            cache_nodes(prefix_nodes),
            empty_locators(),
            value_node,
        )
    }

    pub(super) fn with_cached_prefixes(
        node: Node<'_>,
        prefix_nodes: Arc<[NodeLocator]>,
        inline_prefix_nodes: Arc<[NodeLocator]>,
        value_node: Option<Node<'_>>,
    ) -> Self {
        Self {
            node: NodeLocator::from_node(node),
            outer_prefix_nodes: empty_locators(),
            prefix_nodes,
            inline_prefix_nodes,
            value_node: value_node.map(NodeLocator::from_node),
            go_iota_index: None,
            go_type_node: None,
            ts_enum_base: None,
            ts_enum_offset: None,
        }
    }

    pub(super) fn with_outer_prefix(mut self, outer_prefix_nodes: Arc<[NodeLocator]>) -> Self {
        self.outer_prefix_nodes = outer_prefix_nodes;
        self
    }

    pub(super) const fn with_go_iota_index(mut self, go_iota_index: Option<usize>) -> Self {
        self.go_iota_index = go_iota_index;
        self
    }

    pub(super) fn with_go_type_node(mut self, go_type_node: Option<Node<'_>>) -> Self {
        self.go_type_node = go_type_node.map(NodeLocator::from_node);
        self
    }

    pub(super) fn with_ts_enum_implicit(
        mut self,
        base_node: Option<Node<'_>>,
        offset: usize,
    ) -> Self {
        self.ts_enum_base = base_node.map(NodeLocator::from_node);
        self.ts_enum_offset = Some(offset);
        self
    }

    pub(crate) const fn primary_node(&self) -> NodeLocator {
        self.node
    }

    pub(crate) fn outer_prefix_locators(&self) -> &[NodeLocator] {
        &self.outer_prefix_nodes
    }

    pub(crate) fn prefix_locators(&self) -> &[NodeLocator] {
        &self.prefix_nodes
    }

    pub(crate) fn inline_prefix_locators(&self) -> &[NodeLocator] {
        &self.inline_prefix_nodes
    }

    pub(crate) fn outer_prefix_slice_key(&self) -> (usize, usize) {
        slice_key(&self.outer_prefix_nodes)
    }

    pub(crate) fn prefix_slice_key(&self) -> (usize, usize) {
        slice_key(&self.prefix_nodes)
    }

    pub(crate) fn inline_prefix_slice_key(&self) -> (usize, usize) {
        slice_key(&self.inline_prefix_nodes)
    }

    pub(crate) const fn value_locator(&self) -> Option<NodeLocator> {
        self.value_node
    }

    pub(crate) const fn go_iota_index(&self) -> Option<usize> {
        self.go_iota_index
    }

    pub(crate) const fn go_type_locator(&self) -> Option<NodeLocator> {
        self.go_type_node
    }

    pub(crate) const fn ts_enum_base_locator(&self) -> Option<NodeLocator> {
        self.ts_enum_base
    }

    pub(crate) const fn ts_enum_offset(&self) -> Option<usize> {
        self.ts_enum_offset
    }

    pub(crate) fn resolve_primary<'tree>(&self, root: Node<'tree>) -> Option<Node<'tree>> {
        self.node.resolve(root)
    }

    pub(crate) fn resolve_without_prefixes<'tree>(
        &self,
        root: Node<'tree>,
    ) -> Option<SymbolMatch<'tree>> {
        let resolve_opt =
            |opt: Option<NodeLocator>| opt.map_or(Some(None), |loc| loc.resolve(root).map(Some));
        Some(SymbolMatch {
            node: self.node.resolve(root)?,
            prefix_nodes: Vec::new(),
            inline_prefix_nodes: Vec::new(),
            prefix_slice_keys: [self.outer_prefix_slice_key(), self.prefix_slice_key()],
            inline_prefix_slice_key: self.inline_prefix_slice_key(),
            value_node: resolve_opt(self.value_node)?,
            go_iota_index: self.go_iota_index,
            go_type_node: resolve_opt(self.go_type_node)?,
            ts_enum_base_node: resolve_opt(self.ts_enum_base)?,
            ts_enum_offset: self.ts_enum_offset,
        })
    }

    pub(crate) fn resolve<'tree>(&self, root: Node<'tree>) -> Option<SymbolMatch<'tree>> {
        let mut prefix_nodes =
            Vec::with_capacity(self.outer_prefix_nodes.len() + self.prefix_nodes.len());
        resolve_locators_linear(root, &self.outer_prefix_nodes, &mut prefix_nodes)?;
        resolve_locators_linear(root, &self.prefix_nodes, &mut prefix_nodes)?;
        let mut inline_prefix_nodes = Vec::with_capacity(self.inline_prefix_nodes.len());
        resolve_locators_linear(root, &self.inline_prefix_nodes, &mut inline_prefix_nodes)?;
        let resolve_opt =
            |opt: Option<NodeLocator>| opt.map_or(Some(None), |loc| loc.resolve(root).map(Some));
        Some(SymbolMatch {
            node: self.node.resolve(root)?,
            prefix_nodes,
            inline_prefix_nodes,
            prefix_slice_keys: [self.outer_prefix_slice_key(), self.prefix_slice_key()],
            inline_prefix_slice_key: self.inline_prefix_slice_key(),
            value_node: resolve_opt(self.value_node)?,
            go_iota_index: self.go_iota_index,
            go_type_node: resolve_opt(self.go_type_node)?,
            ts_enum_base_node: resolve_opt(self.ts_enum_base)?,
            ts_enum_offset: self.ts_enum_offset,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct SymbolScopeId(usize);

impl SymbolScopeId {
    pub(super) const ROOT: Self = Self(0);
}

#[derive(Debug, Default)]
struct SymbolTrieNode {
    children: BTreeMap<String, SymbolScopeId>,
    matches: Vec<CachedSymbolMatch>,
}

/// Hierarchical parent-indexed symbol trie storing each selector segment once to prevent
/// $O(N^2)$ key-prefix amplification on long enclosing container names.
#[derive(Debug)]
pub(crate) struct CachedSymbolIndex {
    nodes: Vec<SymbolTrieNode>,
}

impl Default for CachedSymbolIndex {
    fn default() -> Self {
        Self::new()
    }
}

impl CachedSymbolIndex {
    pub(super) fn new() -> Self {
        Self {
            nodes: vec![SymbolTrieNode::default()],
        }
    }

    pub(crate) fn get(&self, selector: &str) -> Option<&[CachedSymbolMatch]> {
        if selector.is_empty() {
            return None;
        }
        let mut cur = SymbolScopeId::ROOT;
        for seg in split_selector_segments(selector) {
            cur = *self.nodes[cur.0].children.get(seg)?;
        }
        let matches = &self.nodes[cur.0].matches;
        (!matches.is_empty()).then_some(matches.as_slice())
    }

    pub(crate) fn contains_key(&self, name: &str) -> bool {
        self.get(name).is_some()
    }

    #[cfg(test)]
    pub(crate) fn keys(&self) -> impl Iterator<Item = &str> {
        self.nodes
            .iter()
            .flat_map(|node| node.children.keys().map(String::as_str))
    }

    pub(crate) fn iter_matches(&self) -> impl Iterator<Item = &CachedSymbolMatch> {
        self.nodes.iter().flat_map(|node| node.matches.iter())
    }

    /// Searches a module scope for Rust trait implementation scopes (`{type_name}::{Trait}`)
    /// defining `member`, returning `(full_selector, matches)` in deterministic sorted order.
    pub(crate) fn find_rust_trait_impl_matches(
        &self,
        mod_segments: &[&str],
        type_name: &str,
        member: &str,
    ) -> Vec<(String, &[CachedSymbolMatch])> {
        let mut scope = SymbolScopeId::ROOT;
        for &seg in mod_segments {
            let Some(&next) = self.nodes[scope.0].children.get(seg) else {
                return Vec::new();
            };
            scope = next;
        }
        let prefix = format!("{type_name}::");
        let mod_prefix = if mod_segments.is_empty() {
            String::new()
        } else {
            format!("{}.", mod_segments.join("."))
        };
        let mut hits = Vec::new();
        for (key, &trait_scope) in self.nodes[scope.0].children.range(prefix.clone()..) {
            if !key.starts_with(&prefix) {
                break;
            }
            if let Some(&member_scope) = self.nodes[trait_scope.0].children.get(member) {
                let matches = &self.nodes[member_scope.0].matches;
                if !matches.is_empty() {
                    hits.push((format!("{mod_prefix}{key}.{member}"), matches.as_slice()));
                }
            }
        }
        hits
    }

    fn enter_single(&mut self, scope: SymbolScopeId, segment: &str) -> SymbolScopeId {
        if let Some(&child) = self.nodes[scope.0].children.get(segment) {
            return child;
        }
        let child = SymbolScopeId(self.nodes.len());
        self.nodes.push(SymbolTrieNode::default());
        self.nodes[scope.0]
            .children
            .insert(segment.to_owned(), child);
        child
    }

    pub(super) fn enter(&mut self, scope: SymbolScopeId, segment: &str) -> SymbolScopeId {
        if !segment.contains('.') {
            return self.enter_single(scope, segment);
        }
        let mut cur = scope;
        for part in split_selector_segments(segment) {
            cur = self.enter_single(cur, part);
        }
        cur
    }

    pub(super) fn push(&mut self, scope: SymbolScopeId, name: &str, entry: CachedSymbolMatch) {
        if name.is_empty() {
            return;
        }
        let target = self.enter(scope, name);
        self.nodes[target.0].matches.push(entry);
    }

    pub(super) fn push_path<S: AsRef<str>>(
        &mut self,
        scope: SymbolScopeId,
        segs: &[S],
        entry: CachedSymbolMatch,
    ) {
        if segs.is_empty() {
            return;
        }
        let mut cur = scope;
        for seg in segs {
            let seg = seg.as_ref();
            if seg.is_empty() {
                return;
            }
            cur = self.enter_single(cur, seg);
        }
        self.nodes[cur.0].matches.push(entry);
    }

    pub(super) fn push_if_indexed(&mut self, scope: SymbolScopeId, name: &str, node: Node<'_>) {
        self.push_if_indexed_path(scope, &[name], node);
    }

    pub(super) fn push_if_indexed_after(
        &mut self,
        scope: SymbolScopeId,
        name: &str,
        node: Node<'_>,
    ) {
        if !name.is_empty()
            && let Some(&child) = self.nodes[scope.0].children.get(name)
            && let Some(first) = self.nodes[child.0].matches.first()
            && node.start_byte() > first.primary_node().start_byte()
        {
            self.nodes[child.0]
                .matches
                .push(CachedSymbolMatch::new(node, None));
        }
    }

    pub(super) fn push_if_indexed_path<S: AsRef<str>>(
        &mut self,
        scope: SymbolScopeId,
        segs: &[S],
        node: Node<'_>,
    ) {
        if segs.is_empty() {
            return;
        }
        let mut cur = scope;
        for seg in segs {
            let seg = seg.as_ref();
            if seg.is_empty() {
                return;
            }
            let Some(&child) = self.nodes[cur.0].children.get(seg) else {
                return;
            };
            cur = child;
        }
        if !self.nodes[cur.0].matches.is_empty() {
            self.nodes[cur.0]
                .matches
                .push(CachedSymbolMatch::new(node, None));
        }
    }

    pub(super) fn push_at(&mut self, scope: SymbolScopeId, entry: CachedSymbolMatch) {
        self.nodes[scope.0].matches.push(entry);
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.nodes.iter().filter(|n| !n.matches.is_empty()).count()
    }

    #[cfg(test)]
    pub(super) fn selector_paths(&self) -> Vec<String> {
        let mut out = Vec::new();
        let mut stack: Vec<(SymbolScopeId, String)> = vec![(SymbolScopeId::ROOT, String::new())];
        while let Some((scope, prefix)) = stack.pop() {
            let node = &self.nodes[scope.0];
            if !node.matches.is_empty() && !prefix.is_empty() {
                out.push(prefix.clone());
            }
            for (seg, &child) in node.children.iter().rev() {
                let next = if prefix.is_empty() {
                    seg.clone()
                } else {
                    format!("{prefix}.{seg}")
                };
                stack.push((child, next));
            }
        }
        out
    }
}

fn split_selector_segments(selector: &str) -> impl Iterator<Item = &str> {
    let bytes = selector.as_bytes();
    let mut start = 0usize;
    let mut pos = 0usize;
    let mut paren_depth = 0usize;
    let mut finished = false;
    std::iter::from_fn(move || {
        if finished {
            return None;
        }
        while pos < bytes.len() {
            match bytes[pos] {
                b'(' => paren_depth += 1,
                b')' => paren_depth = paren_depth.saturating_sub(1),
                b'.' if paren_depth == 0 => {
                    let seg = &selector[start..pos];
                    pos += 1;
                    start = pos;
                    return Some(seg);
                }
                _ => {}
            }
            pos += 1;
        }
        finished = true;
        Some(&selector[start..])
    })
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/languages/index.rs"]
mod tests;
