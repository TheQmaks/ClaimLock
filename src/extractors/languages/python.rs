use std::collections::HashSet;

use tree_sitter::Node;

use super::python_class_scope::collect_py_class_globals;
use super::python_rebindings::{
    PyRebinding, PyTarget, PyWalkCtx, collect_py_def_header_rebindings, collect_py_rebindings,
    collect_py_targets,
};
use super::{
    CachedSymbolIndex, CachedSymbolMatch, MAX_AST_DEPTH, MAX_SYMBOL_NESTING_DEPTH, SymbolScopeId,
    node_text,
};

pub(super) fn index(root: Node<'_>, src: &[u8], index: &mut CachedSymbolIndex) {
    let mut worklist: Vec<(Node<'_>, SymbolScopeId, usize)> = vec![(root, SymbolScopeId::ROOT, 0)];
    let mut all_rebindings: Vec<PyRebinding<'_, '_>> = Vec::new();
    while let Some((parent, scope, depth)) = worklist.pop() {
        let mut class_globals = HashSet::new();
        if scope != SymbolScopeId::ROOT {
            collect_py_class_globals(parent, src, &mut class_globals);
        }
        let mut local_bound = HashSet::new();
        let mut maybe_unbound = HashSet::new();
        let mut nested_classes: Vec<(Node<'_>, SymbolScopeId, usize)> = Vec::new();
        let mut ctx = PyWalkCtx {
            src,
            scope,
            globals: &class_globals,
            local_bound: &mut local_bound,
            maybe_unbound: &mut maybe_unbound,
            in_cond_class: false,
            in_conditional: false,
            rebindings: &mut all_rebindings,
        };
        let mut cursor = parent.walk();
        for child in parent.children(&mut cursor) {
            match child.kind() {
                "decorated_definition" => {
                    if let Some(def) = child.child_by_field_name("definition") {
                        index_def_or_global(
                            child,
                            def,
                            depth,
                            &mut ctx,
                            index,
                            &mut nested_classes,
                        );
                        collect_py_def_header_rebindings(child, def, &mut ctx);
                    }
                }
                "function_definition" | "class_definition" => {
                    index_def_or_global(child, child, depth, &mut ctx, index, &mut nested_classes);
                    collect_py_def_header_rebindings(child, child, &mut ctx);
                }
                "expression_statement" => index_py_expr_stmt(child, &mut ctx, index),
                "type_alias_statement" => {
                    if let Some(left) = child.child_by_field_name("left") {
                        let name = extract_type_alias_name(left, src);
                        if ctx.globals.contains(name) {
                            ctx.push_ident(name, child);
                        } else {
                            ctx.record_local_bound(name, false);
                            index.push(
                                scope,
                                name,
                                CachedSymbolMatch::new(child, child.child_by_field_name("right")),
                            );
                        }
                    }
                    if let Some(right) = child.child_by_field_name("right") {
                        collect_py_rebindings(right, &mut ctx, 0);
                    }
                }
                "import_statement" | "import_from_statement" | "future_import_statement" => {
                    collect_py_import_rebindings(child, &mut ctx);
                }
                "delete_statement" | "if_statement" | "try_statement" | "for_statement"
                | "with_statement" | "while_statement" | "match_statement" | "assert_statement"
                | "raise_statement" => collect_py_rebindings(child, &mut ctx, 0),
                _ => {}
            }
        }
        for item in nested_classes.into_iter().rev() {
            worklist.push(item);
        }
    }
    // Flush after all nested classes are indexed so module-level `C.ATTR = ...` sees `C.ATTR`.
    for (scope, target, node) in all_rebindings {
        match target {
            PyTarget::Ident(name) => index.push_if_indexed(scope, name, node),
            PyTarget::ImportIdent(name) => index.push_if_indexed_after(scope, name, node),
            PyTarget::Path(segs) => index.push_if_indexed_path(scope, &segs, node),
        }
    }
}

fn index_py_expr_stmt<'tree>(
    stmt: Node<'tree>,
    ctx: &mut PyWalkCtx<'_, '_, 'tree>,
    index: &mut CachedSymbolIndex,
) {
    let mut inner = stmt.walk();
    for sub in stmt.children(&mut inner) {
        match sub.kind() {
            "assignment" => {
                let mut links = vec![sub];
                let mut rhs = sub.child_by_field_name("right");
                while let Some(next) = rhs
                    && next.kind() == "assignment"
                    && links.len() <= MAX_AST_DEPTH
                {
                    links.push(next);
                    rhs = next.child_by_field_name("right");
                }
                let tail_rhs = rhs.filter(|n| n.kind() != "assignment");
                if let Some(tail) = tail_rhs {
                    collect_py_rebindings(tail, ctx, 0);
                }
                for assign in links {
                    if let Some(left) = assign.child_by_field_name("left") {
                        if left.kind() == "identifier" {
                            let name = node_text(left, ctx.src);
                            if ctx.globals.contains(name) {
                                ctx.push_ident(name, assign);
                            } else {
                                if tail_rhs.is_some() {
                                    ctx.record_local_bound(name, false);
                                }
                                index.push(
                                    ctx.scope,
                                    name,
                                    CachedSymbolMatch::new(assign, tail_rhs),
                                );
                            }
                        } else if tail_rhs.is_some() {
                            collect_py_targets(left, assign, ctx);
                        } else {
                            collect_py_rebindings(left, ctx, 0);
                        }
                    }
                    if let Some(ty) = assign.child_by_field_name("type") {
                        collect_py_rebindings(ty, ctx, 0);
                    }
                }
            }
            "augmented_assignment" => {
                let lhs = sub.child_by_field_name("left");
                let rhs = sub.child_by_field_name("right");
                if lhs.is_some_and(|l| l.kind() == "identifier") {
                    if let Some(right) = rhs {
                        collect_py_rebindings(right, ctx, 0);
                    }
                    if let Some(left) = lhs {
                        collect_py_targets(left, sub, ctx);
                    }
                } else {
                    if let Some(left) = lhs {
                        collect_py_targets(left, sub, ctx);
                    }
                    if let Some(right) = rhs {
                        collect_py_rebindings(right, ctx, 0);
                    }
                }
            }
            _ => collect_py_rebindings(sub, ctx, 0),
        }
    }
}

fn index_def_or_global<'tree>(
    outer: Node<'tree>,
    def: Node<'tree>,
    depth: usize,
    ctx: &mut PyWalkCtx<'_, '_, 'tree>,
    index: &mut CachedSymbolIndex,
    nested_classes: &mut Vec<(Node<'tree>, SymbolScopeId, usize)>,
) {
    let Some(name_node) = def.child_by_field_name("name") else {
        return;
    };
    let name = node_text(name_node, ctx.src);
    if name.is_empty() {
        return;
    }
    if ctx.globals.contains(name) {
        ctx.push_ident(name, outer);
        return;
    }
    ctx.record_local_bound(name, false);
    if ctx.in_cond_class {
        return;
    }
    let sym_scope = index.enter(ctx.scope, name);
    index.push_at(sym_scope, CachedSymbolMatch::new(outer, None));
    if def.kind() == "class_definition"
        && depth < MAX_SYMBOL_NESTING_DEPTH
        && let Some(body) = def.child_by_field_name("body")
    {
        nested_classes.push((body, sym_scope, depth + 1));
    }
}

pub(super) fn collect_py_import_rebindings<'tree>(
    stmt: Node<'tree>,
    ctx: &mut PyWalkCtx<'_, '_, 'tree>,
) {
    let module_id = stmt.child_by_field_name("module_name").map(|n| n.id());
    let mut cur = stmt.walk();
    for sub in stmt.children(&mut cur) {
        if Some(sub.id()) == module_id {
            continue;
        }
        match sub.kind() {
            "dotted_name" => {
                let mut icur = sub.walk();
                if let Some(first) = sub
                    .named_children(&mut icur)
                    .find(|c| c.kind() == "identifier")
                {
                    let name = node_text(first, ctx.src).trim();
                    if !name.is_empty() {
                        ctx.push_import(name, stmt);
                    }
                }
            }
            "aliased_import" => {
                if let Some(alias) = sub.child_by_field_name("alias") {
                    let name = node_text(alias, ctx.src).trim();
                    if !name.is_empty() {
                        ctx.push_import(name, stmt);
                    }
                }
            }
            _ => {}
        }
    }
}

pub(super) fn extract_type_alias_name<'a>(left: Node<'_>, src: &'a [u8]) -> &'a str {
    let target = if left.kind() == "type" {
        let mut cur = left.walk();
        left.named_children(&mut cur)
            .find(|c| c.kind() != "comment")
            .unwrap_or(left)
    } else {
        left
    };
    if target.kind() == "generic_type" {
        let mut cursor = target.walk();
        for child in target.children(&mut cursor) {
            if child.kind() == "identifier" {
                return node_text(child, src).trim();
            }
        }
    }
    let raw = node_text(target, src).trim();
    raw.split('[').next().unwrap_or(raw).trim()
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/languages/python.rs"]
mod tests;
