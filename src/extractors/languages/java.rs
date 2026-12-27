use std::collections::{BTreeMap, BTreeSet};

use tree_sitter::Node;

use super::java_params::{collect_java_dotted_segs, format_formal_parameters};
use super::{
    CachedSymbolIndex, CachedSymbolMatch, ImportBudget, MAX_SYMBOL_NESTING_DEPTH, SymbolScopeId,
    node_text,
};

type JavaWorkItem<'src, 'tree> = (
    Node<'tree>,
    SymbolScopeId,
    usize,
    Option<(&'src str, Node<'tree>)>,
);

struct JavaScopeCtx<'src, 'tree> {
    scope: SymbolScopeId,
    depth: usize,
    record_owner: Option<(&'src str, Node<'tree>)>,
    cached_record_scopes: Option<(SymbolScopeId, Option<SymbolScopeId>)>,
}

pub(super) fn index<'src>(root: Node<'_>, src: &'src [u8], index: &mut CachedSymbolIndex) {
    let mut worklist: Vec<JavaWorkItem<'src, '_>> = vec![(root, SymbolScopeId::ROOT, 0, None)];
    while let Some((parent, scope, depth, record_owner)) = worklist.pop() {
        let mut ctx = JavaScopeCtx {
            scope,
            depth,
            record_owner,
            cached_record_scopes: None,
        };
        let mut nested_work: Vec<JavaWorkItem<'src, '_>> = Vec::new();
        let mut cursor = parent.walk();
        for child in parent.children(&mut cursor) {
            index_java_child(child, src, &mut ctx, index, &mut nested_work);
        }
        for item in nested_work.into_iter().rev() {
            worklist.push(item);
        }
    }
}

fn index_java_child<'src, 'tree>(
    child: Node<'tree>,
    src: &'src [u8],
    ctx: &mut JavaScopeCtx<'src, 'tree>,
    index: &mut CachedSymbolIndex,
    nested_work: &mut Vec<JavaWorkItem<'src, 'tree>>,
) {
    match child.kind() {
        "class_declaration"
        | "interface_declaration"
        | "enum_declaration"
        | "record_declaration"
        | "annotation_type_declaration" => {
            if let Some(name_node) = child.child_by_field_name("name") {
                let name = node_text(name_node, src);
                if !name.is_empty() {
                    let sym_scope = index.enter(ctx.scope, name);
                    index.push_at(sym_scope, CachedSymbolMatch::new(child, None));
                    if ctx.depth < MAX_SYMBOL_NESTING_DEPTH
                        && let Some(body) = child.child_by_field_name("body")
                    {
                        let next_record_owner = (child.kind() == "record_declaration")
                            .then(|| {
                                child
                                    .child_by_field_name("parameters")
                                    .map(|params| (name, params))
                            })
                            .flatten();
                        nested_work.push((body, sym_scope, ctx.depth + 1, next_record_owner));
                    }
                }
            }
        }
        "module_declaration" => {
            if let Some(name_node) = child.child_by_field_name("name") {
                let name = node_text(name_node, src).trim();
                index.push(ctx.scope, name, CachedSymbolMatch::new(child, None));
            }
        }
        "enum_body_declarations" => {
            nested_work.push((child, ctx.scope, ctx.depth, None));
        }
        "enum_constant" => {
            if let Some(name) = child.child_by_field_name("name") {
                index.push(
                    ctx.scope,
                    node_text(name, src),
                    CachedSymbolMatch::new(child, None),
                );
            }
        }
        "method_declaration"
        | "constructor_declaration"
        | "compact_constructor_declaration"
        | "annotation_type_element_declaration"
        | "field_declaration"
        | "constant_declaration" => {
            index_java_member(child, src, ctx, index);
        }
        // tree-sitter-java parses top-level fields in compact source files (JEP 512)
        // as `local_variable_declaration` directly under `program`.
        "local_variable_declaration" if child.parent().is_some_and(|p| p.kind() == "program") => {
            index_java_member(child, src, ctx, index);
        }
        _ => {}
    }
}

fn index_java_member(
    child: Node<'_>,
    src: &[u8],
    ctx: &mut JavaScopeCtx<'_, '_>,
    index: &mut CachedSymbolIndex,
) {
    match child.kind() {
        "method_declaration" | "constructor_declaration" => {
            if let Some(name_node) = child.child_by_field_name("name") {
                let name = node_text(name_node, src);
                if !name.is_empty() {
                    index.push(ctx.scope, name, CachedSymbolMatch::new(child, None));
                    if let Some(params_node) = child.child_by_field_name("parameters") {
                        push_java_overload_keys(index, ctx.scope, name, params_node, child, src);
                    }
                }
            }
        }
        "compact_constructor_declaration" => {
            if let Some(name_node) = child.child_by_field_name("name") {
                let name = node_text(name_node, src);
                if !name.is_empty() {
                    index.push(ctx.scope, name, CachedSymbolMatch::new(child, None));
                    // Per JLS §8.10.4.2, a compact constructor must match the enclosing record name;
                    // gating overload keys prevents O(N^2) amplification from bogus distinct names.
                    if let Some((record_name, params_node)) = ctx.record_owner
                        && name == record_name
                    {
                        let (simple_scope, qual_scope) =
                            *ctx.cached_record_scopes.get_or_insert_with(|| {
                                let simple = format_formal_parameters(params_node, src, false);
                                let s_scope = index.enter(ctx.scope, &format!("{name}({simple})"));
                                let qualified = format_formal_parameters(params_node, src, true);
                                let q_scope = (qualified != simple).then(|| {
                                    index.enter(ctx.scope, &format!("{name}({qualified})"))
                                });
                                (s_scope, q_scope)
                            });
                        index.push_at(simple_scope, CachedSymbolMatch::new(child, None));
                        if let Some(q_scope) = qual_scope {
                            index.push_at(q_scope, CachedSymbolMatch::new(child, None));
                        }
                    }
                }
            }
        }
        "annotation_type_element_declaration" => {
            if let Some(name_node) = child.child_by_field_name("name") {
                let name = node_text(name_node, src);
                if !name.is_empty() {
                    let default_val = child.child_by_field_name("value");
                    index.push(ctx.scope, name, CachedSymbolMatch::new(child, default_val));
                    let call_key = format!("{name}()");
                    index.push(
                        ctx.scope,
                        &call_key,
                        CachedSymbolMatch::new(child, default_val),
                    );
                }
            }
        }
        "field_declaration" | "constant_declaration" | "local_variable_declaration" => {
            let mut fcur = child.walk();
            for sub in child.children(&mut fcur) {
                if sub.kind() == "variable_declarator"
                    && let Some(name) = sub.child_by_field_name("name")
                {
                    index.push(
                        ctx.scope,
                        node_text(name, src),
                        CachedSymbolMatch::new(child, sub.child_by_field_name("value")),
                    );
                }
            }
        }
        _ => {}
    }
}

fn push_java_overload_keys(
    index: &mut CachedSymbolIndex,
    scope: SymbolScopeId,
    name: &str,
    params_node: Node<'_>,
    decl: Node<'_>,
    src: &[u8],
) {
    let simple = format_formal_parameters(params_node, src, false);
    index.push(
        scope,
        &format!("{name}({simple})"),
        CachedSymbolMatch::new(decl, None),
    );
    let qualified = format_formal_parameters(params_node, src, true);
    if qualified != simple {
        index.push(
            scope,
            &format!("{name}({qualified})"),
            CachedSymbolMatch::new(decl, None),
        );
    }
}

pub(super) fn extract_imports(
    root: Node<'_>,
    src: &[u8],
    map: &mut BTreeMap<String, String>,
    all: &mut BTreeSet<String>,
    budget: &mut ImportBudget,
) {
    let mut cursor = root.walk();
    for child in root.children(&mut cursor) {
        if budget.is_exhausted() {
            break;
        }
        if child.kind() != "import_declaration" {
            continue;
        }
        let Some((path, is_wildcard, is_static)) = extract_java_import_path(child, src, budget)
        else {
            continue;
        };
        let canonical = if is_static {
            format!("static {path}")
        } else {
            path
        };
        let raw_path = canonical.strip_prefix("static ").unwrap_or(&canonical);
        let local = (!is_wildcard).then(|| raw_path.rsplit('.').next().unwrap_or(raw_path));
        let keep_prev = local.is_some_and(|n| {
            map.get(n).is_some_and(|prev| {
                let ps = prev.starts_with("static ");
                (!ps || prev.as_str() <= canonical.as_str()) && is_static
            })
        });
        let _ = budget.try_insert_str(map, all, local.filter(|_| !keep_prev), &canonical);
    }
}

fn extract_java_import_path(
    import_decl: Node<'_>,
    src: &[u8],
    budget: &mut ImportBudget,
) -> Option<(String, bool, bool)> {
    let mut path_node = None;
    let mut is_wildcard = false;
    let mut is_static = false;
    let mut cursor = import_decl.walk();
    for child in import_decl.children(&mut cursor) {
        if !child.is_named() {
            if child.kind() == "static" {
                is_static = true;
            }
            continue;
        }
        match child.kind() {
            "asterisk" => is_wildcard = true,
            "scoped_identifier" | "identifier" => path_node = Some(child),
            _ => {}
        }
    }
    let (joined, exhausted) = collect_java_dotted_segs(path_node?, src, false);
    if exhausted {
        budget.mark_exhausted();
    }
    let mut joined = joined?;
    if is_wildcard {
        joined.push_str(".*");
    }
    Some((joined, is_wildcard, is_static))
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/languages/java.rs"]
mod tests;
