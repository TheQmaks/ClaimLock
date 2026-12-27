<p align="center">
  <img src="docs/assets/claimlock-banner.jpg" alt="ClaimLock — Typed AST Lockfile for Docs & AI Agents" width="100%" />
</p>

<p align="center">
  <a href="https://github.com/TheQmaks/ClaimLock/actions/workflows/ci.yml"><img src="https://github.com/TheQmaks/ClaimLock/actions/workflows/ci.yml/badge.svg" alt="CI" /></a>
  <img src="https://img.shields.io/badge/version-v0.3.0-22d3ee" alt="Version v0.3.0" />
  <img src="https://img.shields.io/badge/MSRV-1.88-dea584?logo=rust" alt="Rust MSRV 1.88" />
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-blue.svg" alt="MIT License" /></a>
  <img src="https://img.shields.io/badge/unsafe-forbidden-10b981" alt="unsafe_code = forbid" />
</p>

<p align="center">
  <strong>Deterministic, offline CLI linter and typed AST lockfile for non-compiler-checked claims.</strong><br />
  Keep <code>README.md</code>, <code>docs/</code>, <code>AGENTS.md</code>, <code>CLAUDE.md</code>, and cross-service comments locked to live code and configs.
</p>

<p align="center">
  <a href="#why-claimlock">Why ClaimLock</a> ·
  <a href="#quick-start">Quick Start</a> ·
  <a href="#typed-evidence-slices">Evidence Slices</a> ·
  <a href="#cli-commands">CLI</a> ·
  <a href="#ai-coding-agent-skills">AI Agent Skills</a> ·
  <a href="#pre-commit--ci">Pre-Commit &amp; CI</a> ·
  <a href="#architecture--safety">Architecture</a>
</p>

---

## Why ClaimLock

Compilers and type checkers verify invariants inside a single language, and OpenAPI/Protobuf protect wire schemas — yet every non-trivial repository (especially polyglot monorepos and codebases maintained with AI coding agents) relies on prose facts in `README.md`, `docs/`, `AGENTS.md`, `CLAUDE.md`, and cross-service code comments. When code changes, those facts silently rot.

**ClaimLock** binds individual claims to **typed structural evidence slices** in code and configuration, stores normalized hashes and compact readable snapshots in `claimlock.lock`, and verifies the working tree deterministically in pre-commit and CI — offline, in milliseconds, with zero runtime dependencies.

When code drifts from a documented claim, `claimlock check` pinpoints the exact claim and the structural diff:

```text
[STALE] docs/architecture.md:12 -> handler/messages_handler.py#MessageHandler.process (deps)
  Claim:    Message processing consumes events from AWS SQS.
  Evidence: evidence changed (sha256:8f3c... -> sha256:4a91...)
  Diff:
    --- locked
    +++ live
    @@ -1,3 +1,3 @@
    -call:boto3.client
    +call:kafka.KafkaConsumer
     call:self.validate
    -import:boto3
    +import:kafka.KafkaConsumer
claimlock: checked 14 binding(s), 13 ok, 1 issue(s)
```

```mermaid
flowchart LR
    A["1. Anchor claim<br/>in docs, AGENTS.md, or comments"] --> B["2. claimlock lock<br/>AST/config slice -> SHA-256"]
    B --> C["claimlock.lock<br/>hashes + readable snapshots"]
    C --> D["3. claimlock check<br/>pre-commit / CI"]
    D -->|clean| E["Exit 0: verified"]
    D -->|drift| F["STALE + claim text + diff<br/>review -> claimlock confirm"]
```

> [!IMPORTANT]
> **Anti-rubber-stamp guard:** `claimlock lock` registers `UNLOCKED` bindings and prunes `ORPHAN` entries, but **never** overwrites `STALE` bindings. Drifted claims must be reviewed and explicitly accepted with `claimlock confirm` (which prints the confirmed diff).

---

## Quick Start

### Install

```bash
# Install from GitHub (pinned release tag)
cargo install --locked --git https://github.com/TheQmaks/ClaimLock --tag v0.3.0

# Or build from a local checkout
cargo install --path . --locked
```

### Initialize and anchor your first claims

```bash
# Create .claimlock.toml, claimlock.lock, and optional AI agent skill
claimlock init --agent-skill .agents/skills/claimlock
```

Place lightweight consumer-side directives directly next to claims — target source files stay untouched:

```markdown
Message processing consumes events from AWS SQS.
<!-- claimlock: handler/messages_handler.py#MessageHandler.process (deps) -->
```

```go
// Must match the backend Kafka/SQS topic constant.
// claimlock: backend/events.py#ORDERS_TOPIC (value)
const OrdersTopic = "orders.v1"
```

### Lock, check, inspect, confirm

```bash
claimlock lock                                # Record UNLOCKED anchors & prune ORPHANs
claimlock check                               # Verify entire repo (alias: claimlock lint)
claimlock check --changed-only                # Only bindings touching uncommitted git edits
claimlock check --base main                   # Only bindings touching commits in main...HEAD
claimlock refs backend/events.py#ORDERS_TOPIC # Reverse-lookup claims before refactoring
claimlock confirm docs/features.md            # Explicitly accept reviewed STALE diffs
```

---

## Typed Evidence Slices

Pick the narrowest slice that proves the claim so cosmetic edits (`black`, `ruff`, `prettier`, `rustfmt`), comments (stripped from `(body)` while preserving Go `//go:...` directives), Python docstrings, import alias renames, Java annotation reordering / field initializers / private class members, builtin call noise in `(deps)`, and local variable renames never trigger false alarms.
<!-- claimlock: src/models.rs#SliceKind (signature) -->

| Slice | What it hashes | Noise ignored | Best for |
| :--- | :--- | :--- | :--- |
| `exists` | Target file, symbol, key, or heading exists | All content edits | File paths, module presence, overloaded names |
| `signature` | Declaration header, parameters, return/field types | Function body & private internals | Public APIs, CLI commands, struct/enum contracts |
| `value` | Constant/literal RHS or structured config key value | Surrounding keys, sibling order, formatting | Ports, timeouts, flags, versions, env defaults |
| `deps` | Normalized imports and external call targets | Control flow, renames, builtin noise | Integrations ("uses SQS", "calls Stripe", "atomic write") |
| `body` | Canonical AST subtree or section content | Comments, docstrings, whitespace/formatting | Short algorithms, invariants, Markdown sections |

---

## Polyglot & Offline Support

Single native Rust binary with zero network calls and zero runtime dependencies:
<!-- claimlock: src/extractors/languages/mod.rs#LanguageId (signature) -->
<!-- claimlock: src/extractors/mod.rs#is_structured_config_path (body) -->

| Category | Formats | Capabilities |
| :--- | :--- | :--- |
| **AST languages** (`tree-sitter`) | Python, TypeScript/TSX, JavaScript/JSX, Go, Rust, Java | Qualified symbols (`Class.method`), `#default` exports, Java overload disambiguation, normalized `(signature)`/`(value)`/`(deps)`/`(body)` |
| **Structured configs** | JSON, YAML, TOML, XML (incl. Maven `pom.xml`), `.env` / `.env.*` | Key paths, stable list predicates (`[id="..."]`, `[~="..."]`), unquoted dotted XML keys, bounded streaming DoS caps |
| **Docs & fallback** | Markdown (`#Heading` sections), any text file | CommonMark-aware comment scanning, heading/section extraction, normalized text fallback |

---

## CLI Commands

<!-- claimlock: src/cli/mod.rs#Commands (signature) -->

| Command | Alias | Purpose | Key flags |
| :--- | :--- | :--- | :--- |
| `claimlock check` | `lint` | Verify live directives against `claimlock.lock` | `[paths...]`, `--changed-only`, `--base <git-ref>`, `--strict`, `--format json` |
| `claimlock lock` | — | Register `UNLOCKED` directives and prune `ORPHAN`s (never overwrites `STALE`) | `--dry-run`, `--no-prune`, `--format json` |
| `claimlock confirm` | — | Explicitly accept reviewed `STALE` bindings and print diffs | `<source>` or `--all`, `--target <target>`, `--format json` |
| `claimlock refs <target>` | — | Reverse-lookup all live directives referencing a target before refactoring | `--exact`, `--format json` |
| `claimlock status` | — | Summarize live directives and lockfile binding states | `--format json` |
| `claimlock init` | — | Scaffold `.claimlock.toml`, `claimlock.lock`, and bundled agent skills | `--agent-skill [dir]`, `--onboard-skill [dir]`, `--format json` |

**Exit codes:** `0` verified/clean · `1` drift, broken target, or strict/policy violation · `2` invalid CLI usage, config, or lockfile error.

---

## Directive Syntax & Selectors

```text
claimlock: <target_path>[#<selector>] [(<slice>)] [id=<slug>]
```

- **Default slice:** `value` for structured config keys (`.json`, `.yaml`, `.yml`, `.toml`, `.xml`, `.env` / `.env.*` with `#selector`), and `body` otherwise. <!-- claimlock: src/extractors/mod.rs#default_slice_for (body) -->
- **Paths with spaces:** quote the path: `"path with spaces/app.py"#fn (signature)`.
- **Duplicate target+slice in one file:** disambiguate with `id=<slug>` (`[a-zA-Z0-9._-]+`) only when the same consumer file intentionally binds the exact same `(target, slice)` twice.

<details>
<summary><strong>Advanced selectors: Java overloads, JS/TS default exports, and structured config predicates</strong></summary>

- **Java overloads & constructors:** disambiguate overloaded methods, constructors, and field/method name collisions by parameter types (generics, package prefixes, and whitespace are normalized):
  `src/Gson.java#Gson.fromJson(Reader, Type) (signature)`, `src/Gson.java#Gson.excluder() (signature)`. Bare overloaded names remain valid with `(exists)`.
- **JavaScript/TypeScript default exports:** bind `export default ...`, `export { foo as default }`, and `export { default } from './mod'` using `#default` (e.g. `frontend/vite.config.ts#default (body)` or `(value)`).
- **Structured config predicates (`JSON`, `YAML`, `TOML`, `XML`):** target list items stably instead of fragile `[0]` indices:
  - Keyed equality: `steps[id="coverage-html"].with.path`, `steps[name="Set up Bun"].uses`, `dependency[artifactId="junit"].version`, `services[port=8080].name`
  - Element regex: `dependency-groups.dev[~="^prek\\b"]`, `modules.module[~="^test-"]`
  - Keyed regex: `steps[uses~="^actions/upload-artifact@"].with.path`
  - Unquoted dotted keys (such as Maven `pom.xml#project.properties.maven.compiler.release`) resolve automatically alongside bracketed keys (`["maven.compiler.release"]`).

</details>

---

## AI Coding Agent Skills

ClaimLock ships two bundled skills for AI coding agents — daily claim maintenance (`claimlock`) and legacy repository adoption (`claimlock-onboard`) — installed directly via `claimlock init`:
<!-- claimlock: src/engine/types.rs#DEFAULT_AGENT_SKILL_DIR (value) -->
<!-- claimlock: src/engine/types.rs#DEFAULT_ONBOARD_SKILL_DIR (value) -->

```bash
claimlock init --agent-skill --onboard-skill
```

Or link [skills/claimlock-onboard/SKILL.md](skills/claimlock-onboard/SKILL.md) into your global agent skills directory (`~/.agents/skills/claimlock-onboard`). The `claimlock-onboard` skill guides an agent to configure `.claimlock.toml` excludes, verify every legacy claim against live code/config before anchoring, escalate contradictions instead of locking stale prose, audit `claimlock.lock` snapshots, and finish with a passing `claimlock check --strict`.
<!-- claimlock: skills/claimlock-onboard/SKILL.md (exists) -->

---

## Pre-Commit & CI

The bundled `.pre-commit-hooks.yaml` runs `claimlock-check` with `pass_filenames: false` and `always_run: true`, so editing a target code file without touching its dependent Markdown doc still catches drift.
<!-- claimlock: .pre-commit-hooks.yaml#[0].id (value) -->
<!-- claimlock: .pre-commit-hooks.yaml#[0].pass_filenames (value) -->
<!-- claimlock: Cargo.toml#package.version (value) -->

### `.pre-commit-config.yaml`

```yaml
repos:
  - repo: https://github.com/TheQmaks/ClaimLock
    rev: v0.3.0
    hooks:
      - id: claimlock-check
```

### GitHub Actions

```yaml
name: ClaimLock
on: [pull_request, push]
permissions:
  contents: read
jobs:
  claimlock:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@11d5960a326750d5838078e36cf38b85af677262 # v4.4.0
        with:
          persist-credentials: false
      - uses: dtolnay/rust-toolchain@d915a31d3cb64096b97269d1c7dd6373c82e7d31 # master
        with:
          toolchain: stable
      - name: Install claimlock
        run: cargo install --locked --git https://github.com/TheQmaks/ClaimLock --tag v0.3.0
      - name: Check claims
        run: claimlock check --strict
```

---

## Configuration

`claimlock init` creates `.claimlock.toml` with safe defaults:
<!-- claimlock: src/templates.rs#DEFAULT_CONFIG_TOML (value) -->

```toml
[scan]
include = ["**/*"]
exclude = ["**/*.min.js", "**/*.min.css", "**/*.bundle.js"]
respect_gitignore = true

[check]
fail_on_orphan = true
fail_on_unlocked = true
```

Optionally configure `scan.max_file_bytes` (default: 8 MiB / `8388608` bytes, maximum: 64 MiB). Files above the limit are skipped during scanning; if a previously locked consumer file grows past the limit, `claimlock check` reports it as `BROKEN` and `claimlock lock` aborts atomically instead of pruning its bindings.
<!-- claimlock: src/models.rs#DEFAULT_MAX_FILE_BYTES (value) -->
<!-- claimlock: src/models.rs#MAX_ALLOWED_FILE_BYTES (value) -->

---

## Architecture & Safety

- **Memory & path safety:** `#![forbid(unsafe_code)]`, hop-by-hop repo symlink containment, atomic lockfile persistence, non-blocking regular-file reads, and explicit CPU/memory ceilings across AST and structured config parsers.
- **Dogfooded in CI:** This repository verifies its own `README.md`, `docs/architecture.md`, CI workflow pins, and config invariants with `claimlock check --strict` on every commit.
- See [docs/architecture.md](docs/architecture.md) for the module overview and resource ceilings. <!-- claimlock: docs/architecture.md (exists) -->

## License

MIT — see [LICENSE](LICENSE).
