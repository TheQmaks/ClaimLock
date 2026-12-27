use super::*;
use crate::extractors::languages::{LanguageId, parse_source};

#[test]
fn test_js_root_shadows_require_detects_decl_and_export() {
    // Arrange
    let s1 = "const require = myReq;\nconst a = require('./fake');\n";
    let s2 = "export function require() {}\n";
    let s3 = "const a = require('./real');\n";

    // Act & Assert
    assert!(js_root_shadows_require(
        parse_source(LanguageId::JavaScript, s1)
            .unwrap()
            .root_node(),
        s1.as_bytes()
    ));
    assert!(js_root_shadows_require(
        parse_source(LanguageId::JavaScript, s2)
            .unwrap()
            .root_node(),
        s2.as_bytes()
    ));
    assert!(!js_root_shadows_require(
        parse_source(LanguageId::JavaScript, s3)
            .unwrap()
            .root_node(),
        s3.as_bytes()
    ));
}

#[test]
fn test_js_root_shadows_require_ignores_type_only_imports() {
    // Arrange (#17)
    let ignored = [
        "import type { require } from './t';\n",
        "import type require from './t';\n",
        "import type * as require from './t';\n",
        "import { type require } from './t';\n",
    ];
    let shadowed = [
        "import { require } from './v';\n",
        "import { type as require } from './v';\n",
        "import require from './v';\n",
    ];

    // Act & Assert
    for src in ignored {
        let tree = parse_source(LanguageId::TypeScript, src).unwrap();
        assert!(
            !js_root_shadows_require(tree.root_node(), src.as_bytes()),
            "type-only import should not shadow require: {src}"
        );
    }
    for src in shadowed {
        let tree = parse_source(LanguageId::TypeScript, src).unwrap();
        assert!(
            js_root_shadows_require(tree.root_node(), src.as_bytes()),
            "value import must shadow require: {src}"
        );
    }
}

#[test]
fn test_ts_pass41_ambient_fn_signature_and_namespace_shadow_require_but_string_module_does_not() {
    // Arrange (Pass 41 #13)
    let shadowed = [
        "declare function require(id: string): any;\n",
        "export declare function require(id: string): any;\n",
        "function require(id: string): any;\n",
        "namespace require { export const x = 1; }\n",
        "module require { export const x = 1; }\n",
    ];
    let not_shadowed = ["declare module \"require\" { export const x: number; }\n"];

    // Act & Assert
    for src in shadowed {
        let tree = parse_source(LanguageId::TypeScript, src).unwrap();
        assert!(
            js_root_shadows_require(tree.root_node(), src.as_bytes()),
            "expected require shadow for: {src}"
        );
    }
    for src in not_shadowed {
        let tree = parse_source(LanguageId::TypeScript, src).unwrap();
        assert!(
            !js_root_shadows_require(tree.root_node(), src.as_bytes()),
            "string-literal declare module must not shadow require: {src}"
        );
    }
}
