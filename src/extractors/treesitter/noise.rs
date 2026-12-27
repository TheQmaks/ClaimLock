use tree_sitter::Node;

use crate::extractors::languages::{CachedSymbolIndex, LanguageId, node_text};

use super::import_lookup::ImportLookup;
use super::rust_local_shadows::RustNs;

pub(super) const PRESERVED_RECEIVERS: &[&str] = &["self", "cls", "this", "super"];
pub(super) const JS_TS_BUILTIN_GLOBAL_RECEIVERS: &[&str] =
    &["Object", "Math", "Array", "Number", "String", "Boolean"];

pub(super) const JAVA_LANG_BUILTINS: &[&str] = &[
    "Appendable",
    "AutoCloseable",
    "Boolean",
    "Byte",
    "CharSequence",
    "Character",
    "Class",
    "ClassLoader",
    "Cloneable",
    "Comparable",
    "Deprecated",
    "Double",
    "Enum",
    "Error",
    "Exception",
    "Float",
    "FunctionalInterface",
    "IllegalArgumentException",
    "IllegalStateException",
    "IndexOutOfBoundsException",
    "Integer",
    "Iterable",
    "Long",
    "Math",
    "NullPointerException",
    "Number",
    "Object",
    "Override",
    "Record",
    "Runnable",
    "Runtime",
    "RuntimeException",
    "SafeVarargs",
    "Short",
    "String",
    "StringBuffer",
    "StringBuilder",
    "SuppressWarnings",
    "System",
    "Thread",
    "Throwable",
    "UnsupportedOperationException",
    "Void",
];

const GO_BUILTIN_NOISE_CALLS: &[&str] = &[
    "len",
    "cap",
    "make",
    "new",
    "append",
    "copy",
    "delete",
    "close",
    "complex",
    "real",
    "imag",
    "clear",
    "min",
    "max",
    "panic",
    "recover",
    "print",
    "println",
    "bool",
    "byte",
    "rune",
    "string",
    "error",
    "any",
    "int",
    "int8",
    "int16",
    "int32",
    "int64",
    "uint",
    "uint8",
    "uint16",
    "uint32",
    "uint64",
    "uintptr",
    "float32",
    "float64",
    "complex64",
    "complex128",
];

const JS_TS_BUILTIN_NOISE_CALLS: &[&str] = &[
    "Number",
    "String",
    "Boolean",
    "BigInt",
    "Symbol",
    "Array",
    "Object",
    "parseInt",
    "parseFloat",
    "isNaN",
    "isFinite",
    "Object.keys",
    "Object.values",
    "Object.entries",
    "Math.min",
    "Math.max",
    "Array.isArray",
    "Array.from",
    "Number.isNaN",
    "Number.isFinite",
    "*.map",
    "*.filter",
    "*.forEach",
    "*.reduce",
    "*.some",
    "*.every",
    "*.includes",
    "*.slice",
    "*.join",
    "*.pop",
    "*.shift",
    "*.unshift",
    "*.concat",
    "*.flat",
    "*.flatMap",
    "*.trim",
    "*.split",
    "*.toLowerCase",
    "*.toUpperCase",
    "*.toString",
    "*.valueOf",
];

const RUST_BUILTIN_NOISE_CALLS: &[&str] = &[
    "Ok",
    "Err",
    "Some",
    "*.clone",
    "*.into",
    "*.unwrap",
    "*.expect",
    "*.as_ref",
    "*.as_mut",
    "*.iter",
    "*.into_iter",
    "*.iter_mut",
    "*.collect",
    "*.map",
    "*.filter",
    "*.and_then",
    "*.or_else",
    "*.ok_or",
    "*.ok_or_else",
    "*.unwrap_or",
    "*.unwrap_or_else",
    "*.unwrap_or_default",
    "*.to_string",
    "*.to_owned",
    "*.len",
    "*.is_empty",
    "*.push",
    "*.is_some",
    "*.is_none",
    "*.is_ok",
    "*.is_err",
];

const PYTHON_BUILTIN_NOISE_CALLS: &[&str] = &[
    "len",
    "str",
    "int",
    "float",
    "bool",
    "bytes",
    "list",
    "dict",
    "set",
    "tuple",
    "frozenset",
    "range",
    "enumerate",
    "zip",
    "map",
    "filter",
    "sorted",
    "reversed",
    "min",
    "max",
    "sum",
    "any",
    "all",
    "isinstance",
    "issubclass",
    "type",
    "id",
    "hash",
    "repr",
    "abs",
    "round",
    "chr",
    "ord",
    "super",
    "hasattr",
    "getattr",
    "setattr",
    "delattr",
    "print",
];

const JAVA_BUILTIN_NOISE_CALLS: &[&str] = &[
    "*.toString",
    "*.equals",
    "*.hashCode",
    "*.length",
    "*.size",
    "*.isEmpty",
    "*.contains",
    "*.iterator",
    "*.stream",
    "*.collect",
    "*.map",
    "*.filter",
];

const GO_PREDECLARED_IDENTS: &[&str] = &[
    "bool",
    "byte",
    "complex64",
    "complex128",
    "error",
    "float32",
    "float64",
    "int",
    "int8",
    "int16",
    "int32",
    "int64",
    "rune",
    "string",
    "uint",
    "uint8",
    "uint16",
    "uint32",
    "uint64",
    "uintptr",
    "any",
    "comparable",
    "true",
    "false",
    "iota",
    "nil",
    "append",
    "cap",
    "clear",
    "close",
    "complex",
    "copy",
    "delete",
    "imag",
    "len",
    "make",
    "max",
    "min",
    "new",
    "panic",
    "print",
    "println",
    "real",
    "recover",
];

const PYTHON_PREDECLARED_IDENTS: &[&str] = &[
    "None",
    "True",
    "False",
    "self",
    "cls",
    "int",
    "str",
    "float",
    "bool",
    "bytes",
    "list",
    "dict",
    "set",
    "tuple",
    "object",
    "type",
    "Exception",
    "ValueError",
    "TypeError",
    "KeyError",
    "RuntimeError",
];

const RUST_PREDECLARED_IDENTS: &[&str] = &[
    "self",
    "Self",
    "super",
    "crate",
    "bool",
    "char",
    "str",
    "u8",
    "u16",
    "u32",
    "u64",
    "u128",
    "usize",
    "i8",
    "i16",
    "i32",
    "i64",
    "i128",
    "isize",
    "f32",
    "f64",
    "Option",
    "Result",
    "Some",
    "None",
    "Ok",
    "Err",
    "Vec",
    "String",
    "Box",
    "Copy",
    "Clone",
    "Send",
    "Sync",
    "Sized",
    "Drop",
    "Fn",
    "FnMut",
    "FnOnce",
    "Default",
    "Debug",
    "PartialEq",
    "Eq",
    "PartialOrd",
    "Ord",
    "From",
    "Into",
    "AsRef",
    "AsMut",
    "Iterator",
    "IntoIterator",
];

pub(super) fn is_wildcard_builtin_ident(lang_id: LanguageId, name: &str) -> bool {
    match lang_id {
        LanguageId::Go => GO_PREDECLARED_IDENTS.contains(&name),
        LanguageId::Python => PYTHON_PREDECLARED_IDENTS.contains(&name),
        LanguageId::Rust => RUST_PREDECLARED_IDENTS.contains(&name),
        _ => false,
    }
}

pub(super) fn is_builtin_noise_call(
    lang_id: LanguageId,
    call_name: &str,
    symbol_index: &CachedSymbolIndex,
) -> bool {
    let has_local = !call_name.contains('.')
        && !call_name.contains("::")
        && symbol_index.contains_key(call_name);
    is_builtin_noise_call_in_scope(lang_id, call_name, has_local)
}

pub(super) fn is_builtin_noise_call_in_scope(
    lang_id: LanguageId,
    call_name: &str,
    has_local_item: bool,
) -> bool {
    if has_local_item && !call_name.contains('.') && !call_name.contains("::") {
        return false;
    }
    let list = match lang_id {
        LanguageId::Go => GO_BUILTIN_NOISE_CALLS,
        LanguageId::TypeScript | LanguageId::Tsx | LanguageId::JavaScript => {
            JS_TS_BUILTIN_NOISE_CALLS
        }
        LanguageId::Rust => RUST_BUILTIN_NOISE_CALLS,
        LanguageId::Python => PYTHON_BUILTIN_NOISE_CALLS,
        LanguageId::Java => JAVA_BUILTIN_NOISE_CALLS,
    };
    list.contains(&call_name)
}

pub(super) fn is_unresolved_unqualified_call_in_env(
    lang_id: LanguageId,
    call_name: &str,
    has_rust_scopes: bool,
    active_imports: ImportLookup<'_>,
    has_local_item: bool,
) -> bool {
    if call_name.contains('.') || call_name.contains("::") {
        return false;
    }
    let is_macro = call_name.ends_with('!');
    let bare = call_name.strip_suffix('!').unwrap_or(call_name);
    // Go dot-imports (`import . "pkg"`) only import exported (uppercase-initial) identifiers.
    if lang_id == LanguageId::Go && !bare.chars().next().is_some_and(char::is_uppercase) {
        return false;
    }
    let ns = if is_macro {
        RustNs::Macro
    } else {
        RustNs::Value
    };
    let resolved = if has_rust_scopes {
        active_imports.resolve_rust_ns_ident(bare, ns).is_some()
    } else {
        active_imports.resolve_ident(bare).is_some()
    };
    !bare.is_empty()
        && !resolved
        && !active_imports.is_shadowed(bare)
        && !active_imports.is_rust_ns_shadowed(bare, ns)
        && !has_local_item
}

pub(super) fn is_unresolved_non_rust_wildcard_ident(
    lang_id: LanguageId,
    node: Node<'_>,
    src: &[u8],
    active_imports: ImportLookup<'_>,
    symbol_index: &CachedSymbolIndex,
) -> bool {
    let name = node_text(node, src).trim();
    if lang_id == LanguageId::Go && !name.chars().next().is_some_and(char::is_uppercase) {
        return false;
    }
    !name.is_empty()
        && name != "_"
        && active_imports.resolve_ident(name).is_none()
        && !active_imports.is_shadowed(name)
        && !symbol_index.contains_key(name)
        && !is_wildcard_builtin_ident(lang_id, name)
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/treesitter/noise.rs"]
mod tests;
