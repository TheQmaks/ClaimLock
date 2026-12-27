use std::collections::{BTreeMap, BTreeSet};

use tree_sitter::Node;

use super::{ImportBudget, MAX_AST_DEPTH, node_text, remove_import_and_dotted_children};

pub(crate) struct PythonExtractedImports {
    pub(crate) map: BTreeMap<String, String>,
    pub(crate) multi_map: BTreeMap<String, BTreeSet<String>>,
    pub(crate) all: BTreeSet<String>,
    pub(crate) exhausted: bool,
}

pub(super) fn is_python_control_flow(kind: &str) -> bool {
    matches!(
        kind,
        "module"
            | "if_statement"
            | "elif_clause"
            | "else_clause"
            | "try_statement"
            | "except_clause"
            | "except_group_clause"
            | "finally_clause"
            | "with_statement"
            | "match_statement"
            | "case_clause"
            | "for_statement"
            | "while_statement"
            | "block"
    )
}

pub(super) fn is_python_conditional_branch(kind: &str) -> bool {
    matches!(
        kind,
        "if_statement"
            | "elif_clause"
            | "else_clause"
            | "try_statement"
            | "except_clause"
            | "except_group_clause"
            | "with_statement"
            | "match_statement"
            | "case_clause"
            | "for_statement"
            | "while_statement"
    )
}

pub(crate) fn extract_python_imports_checked(root: Node<'_>, src: &[u8]) -> PythonExtractedImports {
    let (mut map, mut multi_map, mut all, mut budget) = (
        BTreeMap::new(),
        BTreeMap::new(),
        BTreeSet::new(),
        ImportBudget::default(),
    );
    extract_imports_inner(
        root,
        src,
        &mut map,
        Some(&mut multi_map),
        &mut all,
        &mut budget,
    );
    PythonExtractedImports {
        map,
        multi_map,
        all,
        exhausted: budget.is_exhausted(),
    }
}

pub(super) fn extract_imports(
    root: Node<'_>,
    src: &[u8],
    map: &mut BTreeMap<String, String>,
    all: &mut BTreeSet<String>,
    budget: &mut ImportBudget,
) {
    extract_imports_inner(root, src, map, None, all, budget);
}

fn extract_imports_inner(
    root: Node<'_>,
    src: &[u8],
    map: &mut BTreeMap<String, String>,
    mut multi: Option<&mut BTreeMap<String, BTreeSet<String>>>,
    all: &mut BTreeSet<String>,
    budget: &mut ImportBudget,
) {
    let mut local_discard = BTreeMap::new();
    let mut stack = vec![(root, 0usize, false, false)];
    while let Some((node, d, in_local_scope, in_cond)) = stack.pop() {
        if budget.is_exhausted() {
            break;
        }
        if d >= MAX_AST_DEPTH {
            budget.mark_exhausted();
            break;
        }
        match node.kind() {
            "import_statement" | "import_from_statement" | "future_import_statement" => {
                let (target_map, target_multi, eff_cond) = if in_local_scope {
                    (&mut local_discard, None, false)
                } else {
                    (&mut *map, multi.as_deref_mut(), in_cond)
                };
                if node.kind() == "import_statement" {
                    extract_import_stmt_multi(
                        node,
                        src,
                        target_map,
                        target_multi,
                        all,
                        budget,
                        eff_cond,
                    );
                } else {
                    extract_import_from_stmt_multi(
                        node,
                        src,
                        target_map,
                        target_multi,
                        all,
                        budget,
                        eff_cond,
                    );
                }
            }
            "function_definition" | "class_definition" => {
                if let Some(body) = node.child_by_field_name("body") {
                    stack.push((body, d + 1, true, false));
                }
            }
            "decorated_definition" => {
                if let Some(def) = node.child_by_field_name("definition") {
                    stack.push((def, d + 1, true, false));
                }
            }
            kind if is_python_control_flow(kind) => {
                let start = stack.len();
                let mut cursor = node.walk();
                for c in node.children(&mut cursor) {
                    let child_cond = if kind == "try_statement" && c.kind() == "finally_clause" {
                        in_cond
                    } else {
                        in_cond || is_python_conditional_branch(kind)
                    };
                    stack.push((c, d + 1, in_local_scope, child_cond));
                }
                stack[start..].reverse();
            }
            _ => {}
        }
    }
}

/// Extracts imports from a single Python import statement node.
pub(crate) fn extract_python_single_import(
    stmt: Node<'_>,
    src: &[u8],
) -> (BTreeMap<String, String>, BTreeSet<String>, bool) {
    let (mut map, mut all, mut budget) =
        (BTreeMap::new(), BTreeSet::new(), ImportBudget::default());
    match stmt.kind() {
        "import_statement" => extract_import_stmt(stmt, src, &mut map, &mut all, &mut budget),
        "import_from_statement" | "future_import_statement" => {
            extract_import_from_stmt(stmt, src, &mut map, &mut all, &mut budget);
        }
        _ => {}
    }
    (map, all, budget.is_exhausted())
}

/// Extracts module-level Python wildcard imports (`*` / `pkg.*`), excluding local `def`/`class`
/// body wildcards so nested wildcards never leak false drift into sibling functions.
pub(crate) fn extract_python_root_wildcards(root: Node<'_>, src: &[u8]) -> Vec<String> {
    let (mut map, mut all, mut budget) =
        (BTreeMap::new(), BTreeSet::new(), ImportBudget::default());
    let mut stack = vec![(root, 0usize)];
    while let Some((node, d)) = stack.pop() {
        if budget.is_exhausted() || d >= MAX_AST_DEPTH {
            break;
        }
        match node.kind() {
            "import_statement" => extract_import_stmt(node, src, &mut map, &mut all, &mut budget),
            "import_from_statement" | "future_import_statement" => {
                extract_import_from_stmt(node, src, &mut map, &mut all, &mut budget);
            }
            kind if is_python_control_flow(kind) => {
                let start = stack.len();
                let mut cur = node.walk();
                stack.extend(node.children(&mut cur).map(|c| (c, d + 1)));
                stack[start..].reverse();
            }
            _ => {}
        }
    }
    all.into_iter()
        .filter(|imp| imp == "*" || imp.ends_with(".*"))
        .collect()
}

fn remove_dotted_children_only<V>(map: &mut BTreeMap<String, V>, name: &str) -> bool {
    if name.is_empty() || map.is_empty() {
        return false;
    }
    let mut start = String::with_capacity(name.len() + 1);
    start.push_str(name);
    start.push('.');
    let mut end = String::with_capacity(name.len() + 1);
    end.push_str(name);
    end.push('/');
    let keys: Vec<String> = map.range(start..end).map(|(k, _)| k.clone()).collect();
    let had = !keys.is_empty();
    for k in keys {
        map.remove(&k);
    }
    had
}

fn record_python_binding(
    map: &mut BTreeMap<String, String>,
    mut multi: Option<&mut BTreeMap<String, BTreeSet<String>>>,
    key: String,
    val: String,
    in_cond: bool,
    clear_dotted: bool,
) {
    if in_cond {
        if let Some((root, _)) = key.split_once('.')
            && map.get(root).is_some_and(|rv| rv != root)
        {
            if let Some(m) = multi {
                m.entry(key).or_default().insert(val);
            }
            return;
        }
        match map.get(&key) {
            None => {
                map.insert(key, val);
            }
            Some(prev) if prev == &val => {}
            Some(_) => {
                if let Some(m) = multi {
                    m.entry(key).or_default().insert(val);
                }
            }
        }
        return;
    }
    if clear_dotted {
        let had_dotted = remove_dotted_children_only(map, &key);
        if let Some(m) = multi.as_deref_mut() {
            remove_dotted_children_only(m, &key);
        }
        if let Some(prev) = map.remove(&key)
            && prev != val
            && !(had_dotted && prev == key)
            && let Some(m) = multi
        {
            m.entry(key.clone()).or_default().insert(prev);
        }
        map.insert(key, val);
        return;
    }
    match map.get(&key) {
        None => {
            map.insert(key, val);
        }
        Some(prev) if prev == &val => {}
        Some(_) => {
            if let Some(prev) = map.insert(key.clone(), val)
                && let Some(m) = multi
            {
                m.entry(key).or_default().insert(prev);
            }
        }
    }
}

pub(super) fn extract_import_stmt(
    stmt: Node<'_>,
    src: &[u8],
    map: &mut BTreeMap<String, String>,
    all: &mut BTreeSet<String>,
    budget: &mut ImportBudget,
) {
    extract_import_stmt_multi(stmt, src, map, None, all, budget, false);
}

pub(super) fn extract_import_stmt_multi(
    stmt: Node<'_>,
    src: &[u8],
    map: &mut BTreeMap<String, String>,
    mut multi: Option<&mut BTreeMap<String, BTreeSet<String>>>,
    all: &mut BTreeSet<String>,
    budget: &mut ImportBudget,
    in_cond: bool,
) {
    let mut cursor = stmt.walk();
    for sub in stmt.children(&mut cursor) {
        if budget.is_exhausted() {
            return;
        }
        match sub.kind() {
            "dotted_name" => {
                let module = format_python_module_path(sub, src);
                if module.is_empty() {
                    continue;
                }
                let local = module.split('.').next().unwrap_or(&module);
                let extra_bytes = if local == module {
                    0
                } else {
                    local.len().saturating_mul(2)
                };
                let added_bytes = ImportBudget::entry_bytes(Some(&module), module.len())
                    .saturating_add(extra_bytes);
                if !budget.try_consume(added_bytes) {
                    continue;
                }
                record_python_binding(
                    map,
                    multi.as_deref_mut(),
                    local.to_owned(),
                    local.to_owned(),
                    in_cond,
                    false,
                );
                if local != module {
                    record_python_binding(
                        map,
                        multi.as_deref_mut(),
                        module.clone(),
                        module.clone(),
                        in_cond,
                        false,
                    );
                }
                all.insert(module);
            }
            "aliased_import" => {
                if let (Some(orig), Some(alias)) = (
                    sub.child_by_field_name("name"),
                    sub.child_by_field_name("alias"),
                ) {
                    let module = format_python_module_path(orig, src);
                    let local = node_text(alias, src).trim();
                    if !module.is_empty()
                        && budget.try_consume(ImportBudget::entry_bytes(Some(local), module.len()))
                    {
                        if multi.is_none() && local != module {
                            remove_import_and_dotted_children(map, local);
                        }
                        if multi.is_some() {
                            record_python_binding(
                                map,
                                multi.as_deref_mut(),
                                local.to_owned(),
                                module.clone(),
                                in_cond,
                                local != module,
                            );
                        } else {
                            map.insert(local.to_owned(), module.clone());
                        }
                        all.insert(module);
                    }
                }
            }
            _ => {}
        }
    }
}

pub(super) fn extract_import_from_stmt(
    stmt: Node<'_>,
    src: &[u8],
    map: &mut BTreeMap<String, String>,
    all: &mut BTreeSet<String>,
    budget: &mut ImportBudget,
) {
    extract_import_from_stmt_multi(stmt, src, map, None, all, budget, false);
}

pub(super) fn extract_import_from_stmt_multi(
    stmt: Node<'_>,
    src: &[u8],
    map: &mut BTreeMap<String, String>,
    mut multi: Option<&mut BTreeMap<String, BTreeSet<String>>>,
    all: &mut BTreeSet<String>,
    budget: &mut ImportBudget,
    in_cond: bool,
) {
    let (module_id, module) = if stmt.kind() == "future_import_statement" {
        (None, "__future__".to_owned())
    } else {
        let module_node = stmt.child_by_field_name("module_name");
        (
            module_node.map(|n| n.id()),
            module_node
                .map(|n| format_python_module_path(n, src))
                .unwrap_or_default(),
        )
    };
    let mut cursor = stmt.walk();
    for sub in stmt.children(&mut cursor) {
        if Some(sub.id()) == module_id {
            continue;
        }
        let ok = match sub.kind() {
            "dotted_name" => {
                let name = format_python_module_path(sub, src);
                try_insert_python_from(
                    budget,
                    map,
                    multi.as_deref_mut(),
                    all,
                    Some(&name),
                    (&module, &name),
                    in_cond,
                )
            }
            "aliased_import" => {
                if let (Some(orig), Some(alias)) = (
                    sub.child_by_field_name("name"),
                    sub.child_by_field_name("alias"),
                ) {
                    let name = format_python_module_path(orig, src);
                    let local = node_text(alias, src).trim();
                    try_insert_python_from(
                        budget,
                        map,
                        multi.as_deref_mut(),
                        all,
                        Some(local),
                        (&module, &name),
                        in_cond,
                    )
                } else {
                    true
                }
            }
            "wildcard_import" => try_insert_python_from(
                budget,
                map,
                multi.as_deref_mut(),
                all,
                None,
                (&module, "*"),
                in_cond,
            ),
            _ => true,
        };
        if !ok {
            return;
        }
    }
}

fn try_insert_python_from(
    budget: &mut ImportBudget,
    map: &mut BTreeMap<String, String>,
    multi: Option<&mut BTreeMap<String, BTreeSet<String>>>,
    all: &mut BTreeSet<String>,
    local: Option<&str>,
    (module, member): (&str, &str),
    in_cond: bool,
) -> bool {
    let sep = if module.is_empty() || module.ends_with('.') {
        ""
    } else {
        "."
    };
    let canonical_len = module
        .len()
        .saturating_add(sep.len())
        .saturating_add(member.len());
    if !budget.try_consume(ImportBudget::entry_bytes(local, canonical_len)) {
        return false;
    }
    let mut canonical = String::with_capacity(canonical_len);
    canonical.push_str(module);
    canonical.push_str(sep);
    canonical.push_str(member);
    if let Some(name) = local {
        if multi.is_some() {
            record_python_binding(
                map,
                multi,
                name.to_owned(),
                canonical.clone(),
                in_cond,
                true,
            );
        } else {
            remove_import_and_dotted_children(map, name);
            map.insert(name.to_owned(), canonical.clone());
        }
    }
    all.insert(canonical);
    true
}

fn format_python_module_path(node: Node<'_>, src: &[u8]) -> String {
    match node.kind() {
        "dotted_name" => {
            let mut segs = Vec::new();
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                if child.kind() == "identifier" {
                    let text = node_text(child, src).trim();
                    if !text.is_empty() {
                        segs.push(text);
                    }
                }
            }
            segs.join(".")
        }
        "relative_import" => {
            let mut out = String::new();
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                match child.kind() {
                    "import_prefix" => {
                        let dots = node_text(child, src).bytes().filter(|&b| b == b'.').count();
                        for _ in 0..dots {
                            out.push('.');
                        }
                    }
                    "dotted_name" => out.push_str(&format_python_module_path(child, src)),
                    _ => {}
                }
            }
            out
        }
        _ => node_text(node, src).trim().to_owned(),
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/languages/python_imports.rs"]
mod tests;
