//! Deterministic offline linter and typed AST lockfile for non-compiler-checked claims.
//!
//! `claimlock` scans documentation, agent instructions, and source comments for
//! `claimlock:` directives, extracts canonical evidence slices from target files,
//! and verifies them against `claimlock.lock`.

#![warn(missing_docs)]

/// Command-line interface runner and terminal/JSON output formatting.
pub mod cli;
pub(crate) mod config;
/// Core verification, locking, confirmation, reverse-reference, and initialization engine.
pub mod engine;
/// Error types and stable CLI error codes.
pub mod errors;
/// Language, structured-config, Markdown, and plain-text evidence extractors.
pub mod extractors;
/// Lockfile model and atomic TOML persistence (`claimlock.lock`).
pub mod lockfile;
/// Shared domain types for slices, bindings, issues, and evidence results.
pub mod models;
pub(crate) mod scanner;
pub(crate) mod templates;

#[cfg(test)]
#[path = "../tests/support/mod.rs"]
pub(crate) mod test_support;
