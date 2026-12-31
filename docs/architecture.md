# ClaimLock Architecture

This document summarizes ClaimLock's core invariants and verifies them against the live Rust codebase using ClaimLock itself.

## Evidence Model

ClaimLock defines five typed evidence slices (`body`, `deps`, `exists`, `signature`, `value`) in `SliceKind`.
<!-- claimlock: src/models.rs#SliceKind (signature) -->

Every extracted canonical evidence string is hashed with SHA-256 and truncated to 16 bytes (32 lowercase hex characters) with a `sha256:` prefix via `compute_sig`.
<!-- claimlock: src/extractors/mod.rs#compute_sig (body) -->

## Lockfile Format

`claimlock.lock` uses schema version `1` (`LOCKFILE_VERSION`) with bindings sorted lexicographically by `(source, target, slice, id)` and written atomically via temp-file rename.
<!-- claimlock: src/lockfile.rs#LOCKFILE_VERSION (value) -->
<!-- claimlock: src/models.rs#BindingKey (signature) -->
<!-- claimlock: src/lockfile.rs#save_lockfile (deps) -->

## Engine & CLI

`ClaimLockEngine::check` orchestrates repository scanning, union `source ∪ target` scoping (`paths`, `--changed-only`, `--base`), cached evidence extraction, unified snapshot diffing, and exit-code policy evaluation.
<!-- claimlock: src/engine/mod.rs#ClaimLockEngine.check (signature) -->
<!-- claimlock: src/engine/types.rs#CheckOptions (signature) -->

CLI argument parsing and output formatting live in `src/cli/mod.rs` via `run_cli_with_color` (called by `src/main.rs` with TTY/`NO_COLOR` detection) and its non-colored wrapper `run_cli` (used by integration tests and library callers).
<!-- claimlock: src/cli/mod.rs#run_cli (signature) -->

## Module Layout

The codebase is organized by responsibility, with `tests/unit/` mirroring `src/` 1-to-1 via `#[path = "..."]` (enforced by `make test-layout`) alongside `tests/e2e_polyglot.rs`:

- `src/cli/` (`mod.rs`, `format.rs`): CLI subcommand parsing (`run_cli_with_color` and its non-colored wrapper `run_cli`), exit codes, and terminal/JSON formatting.
- `src/config/` (`mod.rs`, `paths.rs`, `repos.rs`, `containment.rs`, `gitignore.rs`, `global_gitignore.rs`, `walk.rs`): `.claimlock.toml` loading, multi-repo `[repos]` mount validation/env overrides (`repos.rs`), hop-by-hop repo containment (`containment.rs`) with `VerifiedDirCache`, bounded regular-file `.gitignore`/worktree/submodule and global git excludes loading (`gitignore.rs`, `global_gitignore.rs`), platform path normalization, parallel/scoped repository walking, and bounded `git` diff/status invocation.
- `src/engine/` (`mod.rs`, `types.rs`, `init.rs`, `issues.rs`, `scope.rs`, `diff.rs`, `snapshot.rs`): `ClaimLockEngine`, options/report types, `init` scaffolding, issue classification, `source ∪ target` scoping, unified snapshot diffs, and single-snapshot `RepoSnapshot`/`EvidenceCache`.
- `src/extractors/`:
  - `mod.rs`: unified `TargetKind` dispatch, `ExtractorRegistry` bounded LRU parse cache, and `compute_sig`.
  - `io.rs`: regular-file inspection, non-blocking opens (`O_NONBLOCK` on Unix), bounded UTF-8/binary reads, snapshot truncation, and newline normalization.
  - `languages/` (`mod.rs`, `index.rs`, `go*.rs`, `java*.rs`, `js_ts*.rs`, `python*.rs`, `rust*.rs`): `tree-sitter` language registry, cached symbol index (`index.rs`), and per-language symbol, scope, rebinding, literal/type, and import extractors.
  - `treesitter/` (`mod.rs`, `cache.rs`, `scope_caches.rs`, `callees.rs`, `dep_filter.rs`, `dep_positions.rs`, `deps.rs`, `deps_budget.rs`, `import_guard.rs`, `import_lookup.rs`, `member_lookup.rs`, `noise.rs`, `normalize*.rs`, `py_signature.rs`, `snapshot.rs`, `local_scopes*.rs`, `py_cond_emit.rs`, `java_*.rs`, `rust_*.rs`): `ParsedSource` (with slice-aware canonical AST-node & shared-subtree memoization, deterministic per-extraction AST visit/byte budgets, and shared-subtree fanout bounds), lazy member/parameter lookup (`member_lookup.rs`), AST normalization and delimiter/language normalization helpers, Python PEP 727/604, private method filtering, and parameter helpers (`py_signature.rs`), dependency filtering (`dep_filter.rs`), dependency & scope extraction (`local_scopes*.rs`, `py_cond_emit.rs`, `java_*.rs`, `rust_*.rs`), AST binding-position classification, import parse-error guard, and readable snapshots.
  - `structured/` (`mod.rs`, `cache.rs`, `dotenv.rs`, `prescan.rs`, `query.rs`, `selector.rs`, `toml_lexer.rs`, `toml_prescan.rs`, `xml.rs`, `yaml.rs`, `yaml_prescan.rs`, `yaml_tags.rs`): bounded-memory pre-scan bounds checks, bounded JSON/YAML/TOML/XML/`.env` parsing (XML groups child elements by tag name so differently-named sibling order is invariant like JSON/YAML/TOML objects while same-tag sibling arrays preserve order), YAML tag/merge resolution (`yaml_tags.rs`), predicate key-path parsing & queries, and per-file query/regex/`PredicateEq` caching with lookup step/byte budgets.
  - `markdown_text/` (`mod.rs`, `headings.rs`, `html_scan.rs`, `inline_html.rs`, `line_cursor.rs`, `lists.rs`, `para_inline.rs`): CommonMark block/list/HTML/inline scanning, Markdown heading/section indexing (with lazy ancestor lookup and per-section evidence memoization), and normalized plain-text fallback.
- `src/scanner/` (`mod.rs`, `comments.rs`, `directive.rs`, `syntax_table.rs`, `markdown.rs`, `markdown_claims.rs`, `mdx.rs`, `generic_strings.rs`, `multiline_scan.rs`, `raw_strings.rs`, `c_splice.rs`, `csharp_strings.rs`, `php_strings.rs`, `shell_*.rs`, `yaml_scan.rs`): parallel directive scanning with binary sniffing, streaming prefilter, AST/generic/dialect comment & string scanners, CommonMark/MDX/HTML/XML directive scanning, and standalone Markdown claim-text resolution (`markdown_claims.rs`).
- Top-level shared modules: `src/lib.rs`, `src/main.rs`, `src/models.rs`, `src/errors.rs`, `src/lockfile.rs`, `src/templates.rs`.

## Resource & DoS Caps

ClaimLock enforces explicit compile-time resource ceilings so adversarial or malformed inputs stay bounded or fail closed:

- **Structured config parsing (`JSON`, `YAML`, `TOML`, `XML`):** bounded-memory pre-scanners (`prescan.rs`, `toml_lexer.rs`, `toml_prescan.rs`, `yaml_prescan.rs`) and streaming budgets bound inputs to `100_000` nodes (`MAX_STRUCTURED_NODES`), `16 MiB` expanded payload (`MAX_STRUCTURED_BYTES`), nesting depth `128` (`MAX_STRUCTURED_DEPTH`), plus XML caps of `1_024` attributes per element (`MAX_XML_ATTRS_PER_ELEMENT`) and `1_024` namespace declarations per document (`MAX_XML_NAMESPACES`) to defeat YAML alias bombs, eager-parse amplification, and quadratic XML namespace expansion.
  <!-- claimlock: src/extractors/structured/mod.rs#MAX_STRUCTURED_NODES (value) -->
  <!-- claimlock: src/extractors/structured/mod.rs#MAX_STRUCTURED_BYTES (value) -->
  <!-- claimlock: src/extractors/structured/mod.rs#MAX_STRUCTURED_DEPTH (value) -->
- **Tree-sitter AST traversal:** canonical evidence extraction (`(body)`, `(signature)`, `(value)`, `(deps)`) fails closed above depth `256` (`MAX_AST_DEPTH`), while language and snapshot traversal helpers bound their walks at `MAX_AST_DEPTH`.
  <!-- claimlock: src/extractors/languages/mod.rs#MAX_AST_DEPTH (value) -->
- **Symlink containment:** hop-by-hop path resolution caps traversal at `40` symlink hops (`MAX_SYMLINK_HOPS`).
  <!-- claimlock: src/config/mod.rs#MAX_SYMLINK_HOPS (value) -->
- **Extractor parse cache:** `ExtractorRegistry` evicts entries via LRU to stay within `64 MiB` (`MAX_CACHE_BYTES`) by default, scaling up to `4 * max_file_bytes` when configured via `with_max_file_bytes` for files larger than `16 MiB`.
  <!-- claimlock: src/extractors/mod.rs#MAX_CACHE_BYTES (value) -->
- **Git subprocess execution:** `--changed-only` and `--base` enforce a `30s` timeout (`GIT_TIMEOUT_SECS`) with bounded pipe reads.
  <!-- claimlock: src/config/walk.rs#GIT_TIMEOUT_SECS (value) -->

## Pre-Commit Hook

The repository ships `.pre-commit-hooks.yaml` with `pass_filenames: false` and `always_run: true` so editing a target code file without editing its dependent Markdown document still triggers drift checks.
<!-- claimlock: .pre-commit-hooks.yaml (body) -->
