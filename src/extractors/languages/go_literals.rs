use std::collections::HashSet;

use tree_sitter::Node;

use super::go_scope::{go_owner_has_type_param_bounded, unwrap_go_labeled};
use super::go_type_index::{
    GoResolvedTopKind, MAX_GO_TYPE_PARAMS, extract_go_type_app, for_each_go_type_spec,
    unwrap_go_paren_and_count_ptrs_steps,
};
use super::{MAX_AST_DEPTH, node_text};

pub(crate) use super::go_type_index::GoFileTypeIndex;

const MAX_GO_TYPE_WORK: usize = 2_048;
const GO_ENV_SMALL_CAP: usize = 8;

fn collect_go_type_params_ordered<'s>(spec: Node<'_>, src: &'s [u8]) -> Option<Vec<&'s str>> {
    let Some(tp_list) = spec.child_by_field_name("type_parameters") else {
        return Some(Vec::new());
    };
    let mut out = Vec::new();
    let mut cur = tp_list.walk();
    for (visited, decl) in tp_list.named_children(&mut cur).enumerate() {
        if visited >= MAX_GO_TYPE_PARAMS * 4 {
            return None;
        }
        if decl.kind() != "type_parameter_declaration" {
            continue;
        }
        let mut ncur = decl.walk();
        for name in decl.children_by_field_name("name", &mut ncur) {
            let t = node_text(name, src).trim();
            if !t.is_empty() {
                if out.len() >= MAX_GO_TYPE_PARAMS {
                    return None;
                }
                out.push(t);
            }
        }
    }
    Some(out)
}

/// Returns `true` when `node` (inside `parent`) is the field-name key of a Go struct composite
/// literal (`struct{...}{Field: 1}`, `Config{Timeout: 5}`, `[]Config{{Timeout: 5}}`,
/// `Items{{Exported: 1}}`, `Box[S]{{Field: 1}}`) whose type is a literal `struct_type` or a
/// same-file `type_spec`/`type_alias` (including bounded generic instantiations) provably
/// resolving to a `struct_type` (with 1-level pointer unwrap on container element/key types),
/// excluding map keys and non-struct named types.
pub(crate) fn is_go_struct_composite_literal_field_key<'a>(
    node: Node<'_>,
    parent: Node<'_>,
    src: &[u8],
    get_types: impl FnOnce() -> Option<&'a GoFileTypeIndex>,
) -> bool {
    matches!(node.kind(), "identifier" | "iota")
        && parent.kind() == "literal_element"
        && parent.parent().is_some_and(|ke| {
            ke.kind() == "keyed_element"
                && ke
                    .child_by_field_name("key")
                    .is_some_and(|k| k.id() == parent.id())
                && is_go_struct_composite_key(ke, src, get_types)
        })
}

fn find_unique_go_type_spec_in_scope<'t>(
    scope: Node<'t>,
    name: &str,
    stop_before_byte: Option<usize>,
    src: &[u8],
) -> Result<Option<Node<'t>>, ()> {
    let mut found: Option<Node<'t>> = None;
    let mut dup = false;
    let mut cur = scope.walk();
    for raw_child in scope.children(&mut cur) {
        if let Some(limit) = stop_before_byte
            && raw_child.start_byte() >= limit
        {
            break;
        }
        let child = unwrap_go_labeled(raw_child);
        if child.kind() != "type_declaration" {
            continue;
        }
        for_each_go_type_spec(child, src, |item_name, name_end_byte, item| {
            if dup || item_name != name {
                return;
            }
            if let Some(limit) = stop_before_byte
                && name_end_byte > limit
            {
                return;
            }
            if found.is_some() {
                dup = true;
            } else {
                found = Some(item);
            }
        });
        if dup {
            return Err(());
        }
    }
    Ok(found)
}

enum GoScopeLookup<'t> {
    Spec(Node<'t>),
    SourceFile(Node<'t>),
    NotFound,
}

fn lookup_go_type_step<'t>(
    start_scope: Option<Node<'t>>,
    name: &str,
    ref_byte: usize,
    src: &[u8],
    go_types: Option<&GoFileTypeIndex>,
) -> (GoScopeLookup<'t>, usize) {
    let mut cur = start_scope;
    for step in 0..MAX_AST_DEPTH {
        let steps = step + 1;
        let Some(scope) = cur else {
            return (GoScopeLookup::NotFound, steps);
        };
        match scope.kind() {
            "source_file" => {
                if go_types.is_some() {
                    return (GoScopeLookup::SourceFile(scope), steps);
                }
                let found = match find_unique_go_type_spec_in_scope(scope, name, None, src) {
                    Ok(Some(spec)) => GoScopeLookup::Spec(spec),
                    Ok(None) | Err(()) => GoScopeLookup::NotFound,
                };
                return (found, steps);
            }
            "block" | "statement_list" => {
                let res = if let Some(idx) = go_types {
                    idx.find_block_spec(scope, name, ref_byte)
                } else {
                    find_unique_go_type_spec_in_scope(scope, name, Some(ref_byte), src)
                };
                match res {
                    Ok(Some(spec)) => return (GoScopeLookup::Spec(spec), steps),
                    Ok(None) => {}
                    Err(()) => return (GoScopeLookup::NotFound, steps),
                }
            }
            "type_spec" | "type_alias" | "function_declaration" | "method_declaration" => {
                let shadowed = match go_types {
                    Some(idx) => idx.owner_has_type_param(scope, name),
                    None => go_owner_has_type_param_bounded(scope, name, src, MAX_GO_TYPE_WORK)
                        .unwrap_or(true),
                };
                if shadowed {
                    return (GoScopeLookup::NotFound, steps);
                }
            }
            _ => {}
        }
        cur = scope.parent();
    }
    (GoScopeLookup::NotFound, MAX_AST_DEPTH)
}

#[derive(Clone, Copy)]
struct GoTypeBinding<'t> {
    node: Node<'t>,
    env_id: usize,
}

enum GoTypeEnvFrame<'t, 's> {
    Small(Vec<(&'s str, GoTypeBinding<'t>)>),
    Sorted(Vec<(&'s str, GoTypeBinding<'t>)>),
}

impl<'t> GoTypeEnvFrame<'t, '_> {
    fn get(&self, name: &str) -> Option<GoTypeBinding<'t>> {
        match self {
            Self::Small(entries) => entries.iter().find(|(k, _)| *k == name).map(|(_, b)| *b),
            Self::Sorted(entries) => entries
                .binary_search_by_key(&name, |(k, _)| *k)
                .ok()
                .map(|idx| entries[idx].1),
        }
    }
}

type GoTypeEnvArena<'t, 's> = Vec<GoTypeEnvFrame<'t, 's>>;

enum GoResolvedNode<'t> {
    Struct,
    Container(Node<'t>, usize),
    Other,
}

struct GoTypeResolver<'a, 't, 's> {
    src: &'s [u8],
    go_types: Option<&'a GoFileTypeIndex>,
    envs: GoTypeEnvArena<'t, 's>,
    hops: usize,
    work_steps: usize,
}

impl<'t> GoTypeResolver<'_, 't, '_> {
    fn resolve(
        &mut self,
        mut ty: Node<'t>,
        mut env_id: usize,
        allow_pointer: bool,
    ) -> GoResolvedNode<'t> {
        let mut ptr_remaining = u8::from(allow_pointer);
        let mut visited: Option<HashSet<usize>> = None;
        loop {
            let (unwrapped, ptrs, unwrap_steps) = unwrap_go_paren_and_count_ptrs_steps(ty);
            if !self.charge_work(1 + unwrap_steps) || ptrs > ptr_remaining {
                return GoResolvedNode::Other;
            }
            ptr_remaining -= ptrs;
            ty = unwrapped;
            match ty.kind() {
                "struct_type" => return GoResolvedNode::Struct,
                "slice_type" | "array_type" | "implicit_length_array_type" | "map_type" => {
                    return GoResolvedNode::Container(ty, env_id);
                }
                _ => {}
            }
            let Some((next_ty, next_env, next_ptrs)) =
                self.step_named_type(ty, env_id, ptr_remaining, &mut visited)
            else {
                return GoResolvedNode::Other;
            };
            match next_ty {
                SourceStep::Done(res) => return res,
                SourceStep::Continue(node) => {
                    ty = node;
                    env_id = next_env;
                    ptr_remaining = next_ptrs;
                }
            }
        }
    }

    fn step_named_type(
        &mut self,
        ty: Node<'t>,
        env_id: usize,
        ptr_remaining: u8,
        visited: &mut Option<HashSet<usize>>,
    ) -> Option<(SourceStep<'t>, usize, u8)> {
        let (cur_name, type_args) = extract_go_type_app(ty, self.src)?;
        let arg_cost = 1 + type_args.as_ref().map_or(0, Vec::len);
        if !self.charge_work(arg_cost) {
            return None;
        }
        if let Some(binding) = env_id
            .checked_sub(1)
            .and_then(|idx| self.envs.get(idx))
            .and_then(|f| f.get(cur_name))
        {
            if type_args.is_some() || !self.bump_hop() {
                return None;
            }
            return Some((
                SourceStep::Continue(binding.node),
                binding.env_id,
                ptr_remaining,
            ));
        }
        let (lookup, scope_steps) = lookup_go_type_step(
            ty.parent(),
            cur_name,
            ty.start_byte(),
            self.src,
            self.go_types,
        );
        if !self.charge_work(scope_steps) {
            return None;
        }
        match lookup {
            GoScopeLookup::Spec(spec) => {
                if (type_args.is_none()
                    && spec.child_by_field_name("type_parameters").is_none()
                    && !visited.get_or_insert_with(HashSet::new).insert(spec.id()))
                    || !self.bump_hop()
                {
                    return None;
                }
                let (rhs, next_env) =
                    self.instantiate_go_spec(spec, type_args.as_deref(), env_id)?;
                Some((SourceStep::Continue(rhs), next_env, ptr_remaining))
            }
            GoScopeLookup::SourceFile(root) => {
                self.step_source_file(root, cur_name, type_args.as_deref(), env_id, ptr_remaining)
            }
            GoScopeLookup::NotFound => None,
        }
    }

    const fn charge_work(&mut self, steps: usize) -> bool {
        self.work_steps = self.work_steps.saturating_add(steps);
        self.work_steps <= MAX_GO_TYPE_WORK
    }

    fn instantiate_go_spec(
        &mut self,
        spec: Node<'t>,
        type_args: Option<&[Node<'t>]>,
        caller_env_id: usize,
    ) -> Option<(Node<'t>, usize)> {
        let params = collect_go_type_params_ordered(spec, self.src)?;
        let rhs = spec.child_by_field_name("type")?;
        if params.is_empty() {
            return type_args.is_none().then_some((rhs, 0));
        }
        let args = type_args?;
        if args.len() != params.len()
            || args.len() > MAX_GO_TYPE_PARAMS
            || self.envs.len() >= MAX_AST_DEPTH
            || !self.charge_work(1 + params.len())
        {
            return None;
        }
        let bindings = params
            .iter()
            .zip(args.iter())
            .filter(|(param, _)| **param != "_")
            .map(|(param, &arg)| {
                (
                    *param,
                    GoTypeBinding {
                        node: arg,
                        env_id: caller_env_id,
                    },
                )
            });
        let frame = if params.len() <= GO_ENV_SMALL_CAP {
            GoTypeEnvFrame::Small(bindings.collect())
        } else {
            let mut sorted: Vec<_> = bindings.collect();
            sorted.sort_by_key(|(k, _)| *k);
            sorted.dedup_by_key(|(k, _)| *k);
            GoTypeEnvFrame::Sorted(sorted)
        };
        let new_env_id = self.envs.len() + 1;
        self.envs.push(frame);
        Some((rhs, new_env_id))
    }

    fn bump_hop(&mut self) -> bool {
        self.hops = self.hops.saturating_add(1);
        self.hops <= MAX_AST_DEPTH
    }

    fn step_source_file(
        &mut self,
        root: Node<'t>,
        cur_name: &str,
        type_args: Option<&[Node<'t>]>,
        env_id: usize,
        ptr_remaining: u8,
    ) -> Option<(SourceStep<'t>, usize, u8)> {
        let index = self.go_types?;
        let rem_hops = MAX_AST_DEPTH.saturating_sub(self.hops);
        let entry = index.resolve_entry(cur_name, rem_hops, ptr_remaining)?;
        self.hops = self.hops.saturating_add(entry.hops);
        if self.hops > MAX_AST_DEPTH || entry.ptrs > ptr_remaining || !self.charge_work(1) {
            return None;
        }
        let next_ptrs = ptr_remaining - entry.ptrs;
        match entry.kind {
            GoResolvedTopKind::Struct if type_args.is_none() => {
                Some((SourceStep::Done(GoResolvedNode::Struct), 0, next_ptrs))
            }
            GoResolvedTopKind::Container(loc) if type_args.is_none() => {
                loc.resolve(root).map(|c| {
                    (
                        SourceStep::Done(GoResolvedNode::Container(c, 0)),
                        0,
                        next_ptrs,
                    )
                })
            }
            GoResolvedTopKind::GenericSpec(loc) => {
                let spec = loc.resolve(root)?;
                let (rhs, next_env) = self.instantiate_go_spec(spec, type_args, env_id)?;
                Some((SourceStep::Continue(rhs), next_env, next_ptrs))
            }
            GoResolvedTopKind::GenericUse(loc) if type_args.is_none() => loc
                .resolve(root)
                .map(|node| (SourceStep::Continue(node), 0, next_ptrs)),
            _ => None,
        }
    }
}

enum SourceStep<'t> {
    Done(GoResolvedNode<'t>),
    Continue(Node<'t>),
}

fn collect_composite_literal_steps(start_lv: Node<'_>) -> Option<(Node<'_>, Vec<bool>, usize)> {
    let mut cur = Some(start_lv);
    // Track elided-type nested literal_value steps (`true` = map key side, `false` = value/elem).
    let mut steps: Vec<bool> = Vec::new();
    for climbed in 0..MAX_AST_DEPTH {
        let lv = cur?;
        if lv.kind() != "literal_value" {
            return None;
        }
        let p = lv.parent()?;
        if p.kind() == "composite_literal" {
            return p
                .child_by_field_name("type")
                .map(|ty| (ty, steps, climbed + 1));
        }
        if p.kind() != "literal_element" {
            return None;
        }
        let gp = p.parent()?;
        if gp.kind() == "keyed_element" {
            let is_key = gp
                .child_by_field_name("key")
                .is_some_and(|k| k.id() == p.id());
            steps.push(is_key);
            cur = gp.parent();
        } else {
            steps.push(false);
            cur = Some(gp);
        }
    }
    None
}

fn is_go_struct_composite_key<'a>(
    ke: Node<'_>,
    src: &[u8],
    get_types: impl FnOnce() -> Option<&'a GoFileTypeIndex>,
) -> bool {
    let Some(lv) = ke.parent() else {
        return false;
    };
    if lv.kind() != "literal_value" {
        return false;
    }
    let go_types = get_types();
    if let Some(cached) = go_types.and_then(|idx| idx.get_cached_literal_is_struct(lv.id())) {
        return cached;
    }
    let res = resolve_composite_literal_is_struct(lv, src, go_types);
    if let Some(idx) = go_types {
        idx.cache_literal_is_struct(lv.id(), res);
    }
    res
}

fn resolve_composite_literal_is_struct(
    lv: Node<'_>,
    src: &[u8],
    go_types: Option<&GoFileTypeIndex>,
) -> bool {
    let Some((mut ty, steps, climb_steps)) = collect_composite_literal_steps(lv) else {
        return false;
    };
    let mut resolver = GoTypeResolver {
        src,
        go_types,
        envs: Vec::new(),
        hops: 0,
        work_steps: 0,
    };
    if !resolver.charge_work(climb_steps) {
        return false;
    }
    let mut env_id = 0usize;
    let mut allow_pointer = false;
    for is_map_key in steps.into_iter().rev() {
        let GoResolvedNode::Container(container, c_env) =
            resolver.resolve(ty, env_id, allow_pointer)
        else {
            return false;
        };
        ty = match container.kind() {
            "slice_type" | "array_type" | "implicit_length_array_type" => {
                let Some(el) = container.child_by_field_name("element") else {
                    return false;
                };
                el
            }
            "map_type" => {
                let field = if is_map_key { "key" } else { "value" };
                let Some(next) = container.child_by_field_name(field) else {
                    return false;
                };
                next
            }
            _ => return false,
        };
        env_id = c_env;
        allow_pointer = true;
    }
    matches!(
        resolver.resolve(ty, env_id, allow_pointer),
        GoResolvedNode::Struct
    )
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/languages/go_literals.rs"]
mod tests;
