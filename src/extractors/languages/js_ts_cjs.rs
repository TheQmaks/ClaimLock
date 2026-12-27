use std::collections::{BTreeMap, BTreeSet, HashSet};

use tree_sitter::Node;

use super::js_ts_rebindings::first_non_comment_named_child;
use super::js_ts_scope::collect_js_pattern_binding_names;
use super::js_ts_strings::decode_js_string_literal;
use super::js_ts_using::{
    collect_ts_using_assignments, extract_cjs_require_target, extract_js_dynamic_import_rhs_target,
    extract_js_static_subscript_key,
};
use super::{ImportBudget, MAX_SYMBOL_NESTING_DEPTH, node_text};

pub(super) fn clear_js_root_decl_bindings(
    decl: Node<'_>,
    src: &[u8],
    map: &mut BTreeMap<String, String>,
    multi_map: &mut BTreeMap<String, BTreeSet<String>>,
) {
    let is_var_decl = decl.kind() == "variable_declaration";
    let mut cur = decl.walk();
    for child in decl.children(&mut cur) {
        if child.kind() == "variable_declarator"
            && (!is_var_decl || child.child_by_field_name("value").is_some())
            && let Some(name) = child.child_by_field_name("name")
        {
            let mut names = HashSet::new();
            collect_js_pattern_binding_names(name, src, &mut names);
            for n in names {
                map.remove(&n);
                multi_map.remove(&n);
            }
        }
    }
}

pub(super) struct CjsDeclSink<'a> {
    pub(super) map: &'a mut BTreeMap<String, String>,
    pub(super) multi_map: Option<&'a mut BTreeMap<String, BTreeSet<String>>>,
    pub(super) all: &'a mut BTreeSet<String>,
    pub(super) budget: &'a mut ImportBudget,
}

pub(super) fn merge_cjs_multi_binding(
    map: &mut BTreeMap<String, String>,
    multi: &mut BTreeMap<String, BTreeSet<String>>,
    key: String,
    val: String,
) {
    if let Some(prev) = map.get(&key) {
        if prev != &val {
            let set = multi.entry(key).or_default();
            set.insert(prev.clone());
            set.insert(val);
        }
    } else {
        map.insert(key, val);
    }
}

pub(super) fn extract_cjs_require_decl(
    decl: Node<'_>,
    src: &[u8],
    sink: &mut CjsDeclSink<'_>,
    clear_non_require_overwrites: bool,
    req_shadowed: bool,
) {
    let is_var_decl = decl.kind() == "variable_declaration";
    let mut cur = decl.walk();
    for child in decl.children(&mut cur) {
        if sink.budget.is_exhausted() {
            return;
        }
        if child.kind() != "variable_declarator" {
            continue;
        }
        let Some(name) = child.child_by_field_name("name") else {
            continue;
        };
        let val_node = child.child_by_field_name("value");
        let target = val_node.and_then(|val| {
            (!req_shadowed)
                .then(|| extract_cjs_require_target(val, src))
                .flatten()
                .or_else(|| extract_js_dynamic_import_rhs_target(val, src))
        });
        if let Some(base) = target {
            if clear_non_require_overwrites {
                let mut lhs_names = HashSet::new();
                collect_js_pattern_binding_names(name, src, &mut lhs_names);
                let mut bound = BTreeMap::new();
                bind_cjs_require_pattern(name, &base, src, &mut bound, sink.all, sink.budget);
                if sink.budget.is_exhausted() {
                    return;
                }
                for n in lhs_names {
                    if let Some(multi) = sink.multi_map.as_deref_mut() {
                        multi.remove(&n);
                    }
                    if !bound.contains_key(&n) {
                        sink.map.remove(&n);
                    }
                }
                sink.map.extend(bound);
            } else if let Some(multi) = sink.multi_map.as_deref_mut() {
                let mut bound = BTreeMap::new();
                bind_cjs_require_pattern(name, &base, src, &mut bound, sink.all, sink.budget);
                if sink.budget.is_exhausted() {
                    return;
                }
                for (k, v) in bound {
                    merge_cjs_multi_binding(sink.map, multi, k, v);
                }
            } else {
                bind_cjs_require_pattern(name, &base, src, sink.map, sink.all, sink.budget);
            }
        } else if clear_non_require_overwrites && !(is_var_decl && val_node.is_none()) {
            let mut names = HashSet::new();
            collect_js_pattern_binding_names(name, src, &mut names);
            for n in names {
                sink.map.remove(&n);
                if let Some(multi) = sink.multi_map.as_deref_mut() {
                    multi.remove(&n);
                }
            }
        }
    }
}

pub(super) fn extract_ts_using_stmt_bindings(
    node: Node<'_>,
    use_root: bool,
    req_shadowed: bool,
    src: &[u8],
    root_map: &mut BTreeMap<String, String>,
    all: &mut BTreeSet<String>,
    budget: &mut ImportBudget,
) {
    for assign in collect_ts_using_assignments(node) {
        if budget.is_exhausted() {
            return;
        }
        let Some(left) = assign.child_by_field_name("left") else {
            continue;
        };
        let mut lhs_names = HashSet::new();
        if use_root {
            collect_js_pattern_binding_names(left, src, &mut lhs_names);
        }
        let mut bound = BTreeMap::new();
        if let Some(right) = assign.child_by_field_name("right") {
            let target = (!req_shadowed)
                .then(|| extract_cjs_require_target(right, src))
                .flatten()
                .or_else(|| extract_js_dynamic_import_rhs_target(right, src));
            if let Some(base) = target {
                bind_cjs_require_pattern(left, &base, src, &mut bound, all, budget);
                if budget.is_exhausted() {
                    return;
                }
            }
        }
        if use_root {
            for name in lhs_names {
                if !bound.contains_key(&name) {
                    root_map.remove(&name);
                }
            }
            root_map.extend(bound);
        }
    }
}

struct CjsBindCtx<'a> {
    src: &'a [u8],
    map: &'a mut BTreeMap<String, String>,
    all: &'a mut BTreeSet<String>,
    budget: &'a mut ImportBudget,
    inserted_any: bool,
}

pub(super) fn bind_cjs_require_pattern(
    name: Node<'_>,
    base: &str,
    src: &[u8],
    map: &mut BTreeMap<String, String>,
    all: &mut BTreeSet<String>,
    budget: &mut ImportBudget,
) {
    let mut ctx = CjsBindCtx {
        src,
        map,
        all,
        budget,
        inserted_any: false,
    };
    let mut stack = vec![(name, base.to_owned(), 0usize)];
    while let Some((node, cur_base, depth)) = stack.pop() {
        if ctx.budget.is_exhausted() {
            return;
        }
        if depth >= MAX_SYMBOL_NESTING_DEPTH {
            ctx.budget.mark_exhausted();
            return;
        }
        match node.kind() {
            "identifier" => {
                let local = node_text(node, ctx.src).trim();
                ctx.inserted_any = true;
                let _ = ctx.budget.try_insert_str(
                    ctx.map,
                    ctx.all,
                    (!local.is_empty()).then_some(local),
                    &cur_base,
                );
            }
            "assignment_pattern" | "object_assignment_pattern" => {
                if let Some(left) = node.child_by_field_name("left") {
                    stack.push((left, cur_base, depth + 1));
                }
            }
            "shorthand_property_identifier_pattern" => {
                let s = node_text(node, ctx.src).trim();
                if !s.is_empty() {
                    ctx.inserted_any = true;
                    let _ = ctx
                        .budget
                        .try_insert_joined(ctx.map, ctx.all, Some(s), &cur_base, s);
                }
            }
            "rest_pattern" => {
                if let Some(inner) = first_non_comment_named_child(node) {
                    stack.push((inner, cur_base, depth + 1));
                }
            }
            "object_pattern" => {
                let produced =
                    bind_cjs_object_pattern(node, &cur_base, depth, &mut ctx, &mut stack);
                if ctx.budget.is_exhausted() {
                    return;
                }
                if !produced {
                    ctx.inserted_any = true;
                    if !ctx.budget.try_insert_str(ctx.map, ctx.all, None, &cur_base) {
                        return;
                    }
                }
            }
            "array_pattern" => {
                if !bind_cjs_array_pattern(node, &cur_base, depth, &mut ctx, &mut stack) {
                    return;
                }
            }
            _ => {
                ctx.inserted_any = true;
                let _ = ctx.budget.try_insert_str(ctx.map, ctx.all, None, &cur_base);
            }
        }
    }
    if !ctx.budget.is_exhausted() && !ctx.inserted_any {
        let _ = ctx.budget.try_insert_str(ctx.map, ctx.all, None, base);
    }
}

fn bind_cjs_object_pattern<'tree>(
    obj: Node<'tree>,
    cur_base: &str,
    depth: usize,
    ctx: &mut CjsBindCtx<'_>,
    stack: &mut Vec<(Node<'tree>, String, usize)>,
) -> bool {
    let mut cur = obj.walk();
    let mut nested = Vec::new();
    let mut produced = false;
    for item in obj.named_children(&mut cur) {
        if ctx.budget.is_exhausted() {
            return false;
        }
        match item.kind() {
            "shorthand_property_identifier_pattern" => {
                let s = node_text(item, ctx.src).trim();
                if !s.is_empty() {
                    ctx.inserted_any = true;
                    produced = true;
                    if !ctx
                        .budget
                        .try_insert_joined(ctx.map, ctx.all, Some(s), cur_base, s)
                    {
                        return false;
                    }
                }
            }
            "object_assignment_pattern" => {
                let Some(left) = item.child_by_field_name("left") else {
                    continue;
                };
                if left.kind() == "shorthand_property_identifier_pattern" {
                    let s = node_text(left, ctx.src).trim();
                    if !s.is_empty() {
                        ctx.inserted_any = true;
                        produced = true;
                        if !ctx
                            .budget
                            .try_insert_joined(ctx.map, ctx.all, Some(s), cur_base, s)
                        {
                            return false;
                        }
                    }
                } else {
                    if !ctx.budget.try_consume(cur_base.len()) {
                        return false;
                    }
                    produced = true;
                    nested.push((left, cur_base.to_owned(), depth + 1));
                }
            }
            "rest_pattern" => {
                if !ctx.budget.try_consume(cur_base.len()) {
                    return false;
                }
                produced = true;
                nested.push((item, cur_base.to_owned(), depth + 1));
            }
            "pair_pattern"
                if !bind_cjs_pair_pattern(
                    item,
                    cur_base,
                    depth,
                    ctx,
                    &mut nested,
                    &mut produced,
                ) =>
            {
                return false;
            }
            _ => {}
        }
    }
    for entry in nested.into_iter().rev() {
        stack.push(entry);
    }
    produced
}

fn bind_cjs_array_pattern<'tree>(
    node: Node<'tree>,
    cur_base: &str,
    depth: usize,
    ctx: &mut CjsBindCtx<'_>,
    stack: &mut Vec<(Node<'tree>, String, usize)>,
) -> bool {
    let mut pushed_rest = false;
    let mut cur = node.walk();
    for item in node.named_children(&mut cur) {
        if item.kind() == "rest_pattern" {
            if !ctx.budget.try_consume(cur_base.len()) {
                return false;
            }
            pushed_rest = true;
            stack.push((item, cur_base.to_owned(), depth + 1));
        }
    }
    if pushed_rest {
        return true;
    }
    ctx.inserted_any = true;
    ctx.budget.try_insert_str(ctx.map, ctx.all, None, cur_base)
}

fn bind_cjs_pair_pattern<'tree>(
    item: Node<'tree>,
    cur_base: &str,
    depth: usize,
    ctx: &mut CjsBindCtx<'_>,
    nested: &mut Vec<(Node<'tree>, String, usize)>,
    produced: &mut bool,
) -> bool {
    let (Some(k), Some(v)) = (
        item.child_by_field_name("key"),
        item.child_by_field_name("value"),
    ) else {
        return true;
    };
    let orig = match k.kind() {
        "property_identifier" | "number" => node_text(k, ctx.src).trim().to_owned(),
        "string" => decode_js_string_literal(node_text(k, ctx.src)),
        "computed_property_name" => {
            let Some(inner) = first_non_comment_named_child(k) else {
                return true;
            };
            let Some(key) = extract_js_static_subscript_key(inner, ctx.src) else {
                return true;
            };
            key
        }
        _ => return true,
    };
    if orig.is_empty() {
        return true;
    }
    let v_node = if v.kind() == "assignment_pattern" {
        v.child_by_field_name("left").unwrap_or(v)
    } else {
        v
    };
    if matches!(v_node.kind(), "object_pattern" | "array_pattern") {
        let next_len = cur_base.len().saturating_add(1).saturating_add(orig.len());
        if !ctx.budget.try_consume(next_len) {
            return false;
        }
        let mut next_base = String::with_capacity(next_len);
        next_base.push_str(cur_base);
        next_base.push('.');
        next_base.push_str(&orig);
        *produced = true;
        nested.push((v_node, next_base, depth + 1));
        return true;
    }
    let local = (v_node.kind() == "identifier")
        .then(|| node_text(v_node, ctx.src).trim())
        .filter(|s| !s.is_empty());
    ctx.inserted_any = true;
    *produced = true;
    ctx.budget
        .try_insert_joined(ctx.map, ctx.all, local, cur_base, &orig)
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/languages/js_ts_cjs.rs"]
mod tests;
