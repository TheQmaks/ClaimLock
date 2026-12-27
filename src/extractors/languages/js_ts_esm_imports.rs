use std::collections::{BTreeMap, BTreeSet};

use tree_sitter::Node;

use super::js_ts_decorators::has_js_type_modifier;
use super::js_ts_strings::decode_js_string_literal;
use super::{ImportBudget, node_text};

pub(super) struct EsmImportSink<'a> {
    pub(super) map: &'a mut BTreeMap<String, String>,
    pub(super) type_map: Option<&'a mut BTreeMap<String, String>>,
    pub(super) all: &'a mut BTreeSet<String>,
    pub(super) budget: &'a mut ImportBudget,
}

impl EsmImportSink<'_> {
    pub(super) fn process_import_statement(&mut self, stmt: Node<'_>, src: &[u8]) {
        if let Some(source_node) = stmt.child_by_field_name("source") {
            let module = decode_js_string_literal(node_text(source_node, src));
            extract_import_stmt(stmt, &module, src, self);
        } else {
            extract_import_require_clause(stmt, src, self);
        }
    }

    fn try_insert_str(&mut self, is_type: bool, local: Option<&str>, canonical: &str) -> bool {
        let map = if is_type {
            self.type_map.as_deref_mut().unwrap_or(&mut *self.map)
        } else {
            &mut *self.map
        };
        self.budget.try_insert_str(map, self.all, local, canonical)
    }

    fn try_insert_joined(
        &mut self,
        is_type: bool,
        local: Option<&str>,
        module: &str,
        member: &str,
    ) -> bool {
        let map = if is_type {
            self.type_map.as_deref_mut().unwrap_or(&mut *self.map)
        } else {
            &mut *self.map
        };
        self.budget
            .try_insert_joined(map, self.all, local, module, member)
    }
}

pub(super) fn extract_import_require_clause(
    stmt: Node<'_>,
    src: &[u8],
    sink: &mut EsmImportSink<'_>,
) {
    let stmt_is_type = has_js_type_modifier(stmt);
    let mut cur = stmt.walk();
    for sub in stmt.children(&mut cur) {
        if sub.kind() != "import_require_clause" {
            continue;
        }
        let Some(source_node) = sub.child_by_field_name("source") else {
            continue;
        };
        let module = decode_js_string_literal(node_text(source_node, src));
        if module.is_empty() {
            continue;
        }
        let mut icur = sub.walk();
        let local = sub
            .named_children(&mut icur)
            .find(|c| c.kind() == "identifier")
            .map(|id| node_text(id, src).trim())
            .filter(|s| !s.is_empty());
        let _ = sink.try_insert_str(stmt_is_type, local, &module);
    }
}

pub(super) fn extract_reexport_stmt(
    stmt: Node<'_>,
    module: &str,
    src: &[u8],
    map: &mut BTreeMap<String, String>,
    all: &mut BTreeSet<String>,
    budget: &mut ImportBudget,
) {
    if module.is_empty() {
        return;
    }
    let mut saw_clause = false;
    let mut emitted_any = false;
    let mut cur = stmt.walk();
    for sub in stmt.children(&mut cur) {
        if budget.is_exhausted() {
            return;
        }
        match sub.kind() {
            "export_clause" => {
                saw_clause = true;
                let mut sc = sub.walk();
                for spec in sub.children(&mut sc) {
                    if spec.kind() == "export_specifier"
                        && let Some(orig) = spec.child_by_field_name("name")
                    {
                        let orig_name = decode_js_string_literal(node_text(orig, src));
                        let ok = if orig_name.is_empty() {
                            budget.try_insert_str(map, all, None, module)
                        } else {
                            budget.try_insert_joined(map, all, None, module, &orig_name)
                        };
                        if !ok {
                            return;
                        }
                        emitted_any = true;
                    }
                }
            }
            "namespace_export" => {
                saw_clause = true;
                if !budget.try_insert_str(map, all, None, module) {
                    return;
                }
                emitted_any = true;
            }
            _ => {}
        }
    }
    if !saw_clause {
        let _ = budget.try_insert_joined(map, all, None, module, "*");
    } else if !emitted_any {
        let _ = budget.try_insert_str(map, all, None, module);
    }
}

fn extract_import_specifier_node(
    node: Node<'_>,
    module: &str,
    stmt_is_type: bool,
    src: &[u8],
    sink: &mut EsmImportSink<'_>,
) -> bool {
    let Some(orig) = node.child_by_field_name("name") else {
        return true;
    };
    let orig_name = decode_js_string_literal(node_text(orig, src));
    let local = node
        .child_by_field_name("alias")
        .map_or(orig_name.as_str(), |a| node_text(a, src).trim());
    let local_opt = (!local.is_empty()).then_some(local);
    let is_type = stmt_is_type || has_js_type_modifier(node);
    if orig_name.is_empty() {
        sink.try_insert_str(is_type, local_opt, module)
    } else {
        sink.try_insert_joined(is_type, local_opt, module, &orig_name)
    }
}

fn extract_namespace_import_node(
    node: Node<'_>,
    module: &str,
    stmt_is_type: bool,
    src: &[u8],
    sink: &mut EsmImportSink<'_>,
) -> bool {
    let mut nc = node.walk();
    for sub in node.children(&mut nc) {
        if sub.kind() == "identifier" {
            let local = node_text(sub, src).trim();
            if !sink.try_insert_str(stmt_is_type, Some(local), module) {
                return false;
            }
        }
    }
    true
}

pub(super) fn extract_import_stmt(
    stmt: Node<'_>,
    module: &str,
    src: &[u8],
    sink: &mut EsmImportSink<'_>,
) {
    let stmt_is_type = has_js_type_modifier(stmt);
    let mut found_clause = false;
    let mut stack = vec![stmt];
    while let Some(node) = stack.pop() {
        if sink.budget.is_exhausted() {
            return;
        }
        match node.kind() {
            "import_specifier" => {
                found_clause = true;
                if !extract_import_specifier_node(node, module, stmt_is_type, src, sink) {
                    return;
                }
            }
            "namespace_import" => {
                found_clause = true;
                if !extract_namespace_import_node(node, module, stmt_is_type, src, sink) {
                    return;
                }
            }
            _ => {
                let is_clause = node.kind() == "import_clause";
                let start = stack.len();
                let mut cc = node.walk();
                for sub in node.children(&mut cc) {
                    if is_clause && sub.kind() == "identifier" {
                        found_clause = true;
                        let local = node_text(sub, src).trim();
                        if !sink.try_insert_joined(stmt_is_type, Some(local), module, "default") {
                            return;
                        }
                    } else if is_clause
                        || matches!(
                            sub.kind(),
                            "import_clause"
                                | "named_imports"
                                | "import_specifier"
                                | "namespace_import"
                        )
                    {
                        stack.push(sub);
                    }
                }
                stack[start..].reverse();
            }
        }
    }
    if !found_clause {
        let _ = sink.try_insert_str(false, None, module);
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/languages/js_ts_esm_imports.rs"]
mod tests;
