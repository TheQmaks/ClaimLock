use std::collections::{BTreeMap, BTreeSet};

use super::{
    EsmImportSink, extract_import_require_clause, extract_import_stmt, extract_reexport_stmt,
};
use crate::extractors::languages::{ImportBudget, LanguageId, parse_source};

#[test]
fn test_js_ts_esm_imports_extracts_ambient_module_deps_into_discard_sink() {
    let src = concat!(
        "declare module 'express' {\n",
        "    import { User } from './user';\n",
        "    import x = require('./req-dep');\n",
        "    export { Foo } from './foo';\n",
        "    export * from './bar';\n",
        "}\n",
    );
    let tree = parse_source(LanguageId::TypeScript, src).unwrap();
    let module_node = tree
        .root_node()
        .named_child(0)
        .unwrap()
        .named_child(0)
        .unwrap();
    let body = module_node.child_by_field_name("body").unwrap();

    let mut discard = BTreeMap::new();
    let mut all = BTreeSet::new();
    let mut budget = ImportBudget::default();
    let mut cur = body.walk();
    for stmt in body.named_children(&mut cur) {
        match stmt.kind() {
            "import_statement" => {
                let mut sink = EsmImportSink {
                    map: &mut discard,
                    type_map: None,
                    all: &mut all,
                    budget: &mut budget,
                };
                if let Some(source) = stmt.child_by_field_name("source") {
                    let raw = source.utf8_text(src.as_bytes()).unwrap();
                    let mod_name = crate::extractors::languages::decode_js_string_literal(raw);
                    extract_import_stmt(stmt, &mod_name, src.as_bytes(), &mut sink);
                } else {
                    extract_import_require_clause(stmt, src.as_bytes(), &mut sink);
                }
            }
            "export_statement" => {
                if let Some(source) = stmt.child_by_field_name("source") {
                    let raw = source.utf8_text(src.as_bytes()).unwrap();
                    let mod_name = crate::extractors::languages::decode_js_string_literal(raw);
                    extract_reexport_stmt(
                        stmt,
                        &mod_name,
                        src.as_bytes(),
                        &mut discard,
                        &mut all,
                        &mut budget,
                    );
                }
            }
            _ => {}
        }
    }

    assert!(!budget.is_exhausted());
    assert!(all.contains("./user.User"), "{all:?}");
    assert!(all.contains("./req-dep"), "{all:?}");
    assert!(all.contains("./foo.Foo"), "{all:?}");
    assert!(all.contains("./bar.*"), "{all:?}");
}
