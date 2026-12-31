<p align="center">
  <img src="docs/assets/claimlock-banner.jpg" alt="ClaimLock — Typed AST Lockfile for Docs & AI Agents" width="100%" />
</p>

<p align="center">
  <a href="https://github.com/TheQmaks/ClaimLock/actions/workflows/ci.yml"><img src="https://github.com/TheQmaks/ClaimLock/actions/workflows/ci.yml/badge.svg" alt="CI" /></a>
  <a href="https://crates.io/crates/claimlock"><img src="https://img.shields.io/crates/v/claimlock.svg?color=22d3ee" alt="crates.io" /></a>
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
  <a href="#how-it-compares">How It Compares</a> ·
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

**Limitation:** ClaimLock does not know whether a sentence in your docs is factually true. It only tells you that the code or config slice you bound to that sentence has changed since it was last confirmed.

---

## Quick Start

### Install

#### Prebuilt binaries (no Rust required)

Download a release archive and verify its SHA-256 against `SHA256SUMS.txt` from [GitHub Releases](https://github.com/TheQmaks/ClaimLock/releases). Available targets: `x86_64-unknown-linux-musl`, `aarch64-unknown-linux-musl`, `aarch64-apple-darwin`, `x86_64-apple-darwin`, and `x86_64-pc-windows-msvc`.

Linux / macOS:

```bash
VERSION="v0.5.0"
# Pick one: x86_64-unknown-linux-musl | aarch64-unknown-linux-musl | aarch64-apple-darwin | x86_64-apple-darwin
TARGET="x86_64-unknown-linux-musl"
ARCHIVE="claimlock-${VERSION}-${TARGET}.tar.gz"
BASE="https://github.com/TheQmaks/ClaimLock/releases/download/${VERSION}"

curl -fsSLO "${BASE}/${ARCHIVE}"
curl -fsSLO "${BASE}/SHA256SUMS.txt"

# Verify checksum (Linux: sha256sum, macOS: shasum)
if command -v sha256sum >/dev/null; then
  grep -F "  ${ARCHIVE}" SHA256SUMS.txt | sha256sum -c -
else
  grep -F "  ${ARCHIVE}" SHA256SUMS.txt | shasum -a 256 -c -
fi

tar -xzf "${ARCHIVE}"
mkdir -p ~/.local/bin
install -m 0755 "claimlock-${VERSION}-${TARGET}/claimlock" ~/.local/bin/claimlock
```

Windows (PowerShell):

```powershell
$ErrorActionPreference = "Stop"
$Version = "v0.5.0"
$Archive = "claimlock-$Version-x86_64-pc-windows-msvc.zip"
$Base = "https://github.com/TheQmaks/ClaimLock/releases/download/$Version"

Invoke-WebRequest "$Base/$Archive" -OutFile $Archive
Invoke-WebRequest "$Base/SHA256SUMS.txt" -OutFile SHA256SUMS.txt

$Match = Select-String -Path SHA256SUMS.txt -Pattern "  $([regex]::Escape($Archive))$"
if (-not $Match) { throw "Checksum entry not found for $Archive" }
$Expected = $Match.Line.Split()[0].ToLower()
$Actual = (Get-FileHash $Archive -Algorithm SHA256).Hash.ToLower()
if ($Actual -ne $Expected) { throw "SHA256 mismatch: expected $Expected, got $Actual" }

Expand-Archive $Archive -DestinationPath . -Force
# Add .\claimlock-$Version-x86_64-pc-windows-msvc to PATH (or copy claimlock.exe to a directory on PATH)
```

#### Build from source (Cargo)

```bash
# Install from crates.io
cargo install claimlock --locked

# Or from GitHub (pinned release tag)
cargo install --locked --git https://github.com/TheQmaks/ClaimLock --tag v0.5.0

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

Pick the narrowest slice that proves the claim so cosmetic edits (`black`, `ruff`, `prettier`, `oxfmt`, `rustfmt`), comments (stripped from `(body)`/`(value)` while preserving Go `//go:...` directives), Python docstrings / private `_helper` class methods / PEP 727 `Annotated[..., Doc("...")]` prose, Python PEP 604 `Optional`/`Union` syntax migrations, TypeScript leading `|`/`&` union/intersection wrapping, Go struct `gofmt` alignment, import alias renames, Java annotation reordering / field initializers / private class members, builtin call noise in `(deps)`, and local variable renames never trigger false alarms.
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
| **AST languages** (`tree-sitter`) | Python, TypeScript/TSX, JavaScript/JSX, Go, Rust, Java | Qualified symbols (`Class.method`), Python & TS/JS parameter selectors (`fn.param`), Rust struct fields / enum variants / `::` & trait-impl fallback, Go struct fields (`Struct.Field`), JS/TS `#default` & named re-exports, Java overload disambiguation, filtered `[dep="..."]`, normalized `(signature)`/`(value)`/`(deps)`/`(body)` |
| **Structured configs** | JSON, YAML, TOML, XML (incl. Maven `pom.xml`), `.env` / `.env.*` | Key paths, stable list predicates (`[id="..."]`, `[~="..."]`), unquoted dotted XML keys, bounded streaming DoS caps |
| **Docs & fallback** | Markdown & MDX (`#Heading` sections), any text file | CommonMark-aware `<!-- ... -->` and MDX `{/* ... */}` comment scanning, heading/section extraction, normalized text fallback |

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
<summary><strong>Advanced selectors: multi-repo mounts, dependency filters, member/param selectors, Rust traits, Java overloads, JS/TS exports, and structured config predicates</strong></summary>

- **Multi-repo mounts (`@alias/...`):** Configure sibling or submodule repositories under `[repos]` in `.claimlock.toml` and reference them as `@alias/path#selector` (for example `@ruff-action/action.yml#inputs.args.default (value)`). Each mounted repository enforces full hop-by-hop path containment inside its own root and supports `CLAIMLOCK_REPO_<ALIAS>` environment overrides in CI.
- **Targeted dependency filters (`(deps)` and `(exists)`):** Filter file- or symbol-level dependencies to a specific library/package prefix (`[dep="..."]`) or regex (`[dep~="..."]`) so unrelated import churn never triggers false alarms:
  `crates/resolver/src/provider.rs#[dep="pubgrub"] (exists)`, `fastapi/responses.py#[dep="starlette.responses"] (deps)`, `crates/cli/src/run.rs#run[dep="dotenvy"] (exists)`, `src/Guardrail.java#[dep="com.fasterxml.jackson.databind.ObjectMapper"] (exists)`.
- **Parameter & member selectors (Python, TS/JS, Rust, Go):** Bind a single function/method parameter, struct field, or enum variant directly without hashing unrelated members:
  - Python & TS/JS parameters (including destructured object defaults `{ separator = ':' }`): `fastapi/applications.py#FastAPI.__init__.docs_url (value)`, `src/format.ts#formatPath.separator (value)`, `src/client.ts#Client.request.timeout (value)`.
  - Rust struct fields & enum variants: `src/config.rs#Config.timeout_ms (signature)`, `src/status.rs#Status::Ok (value)`.
  - Go struct fields (including embedded fields): `pkg/server.go#Config.Timeout (signature)`.
- **Rust `::` paths & trait-impl fallback:** Both `.` and `::` separators work (`src/env.rs#EnvVars::API_URL (value)`, `src/impl.rs#ImplName::FromStr::from_str (body)`). Unambiguous trait-impl methods also resolve directly via `#Type.method` / `#Type::method`; multi-trait collisions report exact `#Type::Trait.method` hints.
- **MDX files (`.mdx`):** Use JSX comments `{/* claimlock: path/to/target (slice) */}` (valid in MDX v2/v3 parsers; HTML `<!-- ... -->` also remains supported).
- **Java overloads & constructors:** disambiguate overloaded methods, constructors, and field/method name collisions by parameter types (generics, package prefixes, and whitespace are normalized):
  `src/Gson.java#Gson.fromJson(Reader, Type) (signature)`, `src/Gson.java#Gson.excluder() (signature)`. Bare overloaded names remain valid with `(exists)`.
- **JavaScript/TypeScript default & barrel re-exports:** bind `export default ...`, `export { foo as default }`, `export { default } from './mod'` using `#default`, and named/aliased/namespace re-exports (`export type { A as B } from './mod'`, `export * as Ns from './mod'`) directly by exported symbol name (`index.ts#B (signature)` or `(deps)`).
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
    rev: v0.5.0
    hooks:
      - id: claimlock-check
```

### GitHub Actions

Download the pinned static Linux binary, verify its SHA-256 against `SHA256SUMS.txt`, and run `claimlock check --strict` without installing Rust:

```yaml
name: ClaimLock
on: [pull_request, push]
permissions:
  contents: read
jobs:
  claimlock:
    runs-on: ubuntu-latest
    env:
      CLAIMLOCK_VERSION: v0.5.0
      CLAIMLOCK_TARGET: x86_64-unknown-linux-musl
    steps:
      - uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1 # v7.0.1
        with:
          persist-credentials: false
      - name: Install claimlock
        run: |
          set -euo pipefail
          ARCHIVE="claimlock-${CLAIMLOCK_VERSION}-${CLAIMLOCK_TARGET}.tar.gz"
          BASE="https://github.com/TheQmaks/ClaimLock/releases/download/${CLAIMLOCK_VERSION}"
          TMP="$(mktemp -d)"
          curl -fsSL "${BASE}/${ARCHIVE}" -o "${TMP}/${ARCHIVE}"
          curl -fsSL "${BASE}/SHA256SUMS.txt" -o "${TMP}/SHA256SUMS.txt"
          (cd "${TMP}" && grep -F "  ${ARCHIVE}" SHA256SUMS.txt | sha256sum -c -)
          tar -xzf "${TMP}/${ARCHIVE}" -C "${TMP}"
          mkdir -p "${HOME}/.local/bin"
          install -m 0755 "${TMP}/claimlock-${CLAIMLOCK_VERSION}-${CLAIMLOCK_TARGET}/claimlock" "${HOME}/.local/bin/claimlock"
          echo "${HOME}/.local/bin" >> "${GITHUB_PATH}"
      - name: Check claims
        run: claimlock check --strict
```

---

## How It Compares

Other tools tackle documentation drift from different angles:

- **[docrot](https://github.com/dager23/docrot)** (Python) scans existing Markdown, reStructuredText, and agent context files with no manual markup. It uses `griffe` static analysis and git history to find symbols, file paths, relative links, and `make`/`tox`/`npm` targets that already broke (along with the commit that broke them), and also offers opt-in AST-normalized body anchors. **Where docrot is better:** in a Python repository where you want to find broken references across existing prose right away without annotating anything first. **Where ClaimLock differs:** ClaimLock only checks places you explicitly annotate, but covers six languages (Python, TypeScript/JS, Go, Rust, Java) plus JSON, YAML, TOML, XML, and `.env`, runs as a single static binary without Python or git history, lets you lock narrower slices (`exists`, `signature`, `value`, `deps`, `body`) instead of only whole bodies, and keeps `lock` separate from `confirm` so stale entries are never overwritten without reviewing the diff.
- **[ctxops](https://github.com/yuxfeng275/ctxops)** (Node/TypeScript) automatically maps AI context files (`AGENTS.md`, `CLAUDE.md`, Cursor/Cline/Windsurf/Copilot rules) to code paths using directory conventions, content scans, and git co-change history, then reports PR-level drift, age-based staleness, and directory coverage (`ctx doctor`, `ctx status`). **Where ctxops is better:** when you want quick repo-wide mapping, freshness thresholds, and coverage tracking across AI context files without writing anchors by hand. **Where ClaimLock differs:** ClaimLock will not warn about unannotated files or undocumented directories; in return, it checks exact AST symbols and structured config keys offline (ignoring formatting, comments, and unrelated edits in the same file) and works inside cross-service source comments as well as Markdown.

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

### Multi-Repository Mounts

To bind claims across separate repositories (sibling checkouts or git submodules), declare explicit mount aliases under `[repos]` in `.claimlock.toml`:

```toml
[repos]
api = "../api-service"
ruff-action = "../ruff-action"
```

Reference mounted targets with `@alias/path#selector`:

```markdown
The GitHub Action defaults to `check`.
<!-- claimlock: @ruff-action/action.yml#inputs.args.default (value) -->
```

- In CI, override any mount path with `CLAIMLOCK_REPO_<ALIAS>` (non-alphanumeric characters become `_`, e.g., `CLAIMLOCK_REPO_RUFF_ACTION=/path/to/checkout`).
- `claimlock check --changed-only`, `claimlock refs @alias`, and `claimlock confirm --target @alias/...` work across mounted repositories while keeping full path/symlink containment per mount root.
- When running inside a git submodule whose enclosing super-repo holds `.claimlock.toml` or `claimlock.lock`, ClaimLock automatically walks up to the super-repo root.

---

## Architecture & Safety

- **Memory & path safety:** `#![forbid(unsafe_code)]`, hop-by-hop repo symlink containment, atomic lockfile persistence, non-blocking regular-file reads, and explicit CPU/memory ceilings across AST and structured config parsers.
- **Dogfooded in CI:** This repository verifies its own `README.md`, `docs/architecture.md`, CI workflow pins, and config invariants with `claimlock check --strict` on every commit.
- See [docs/architecture.md](docs/architecture.md) for the module overview and resource ceilings. <!-- claimlock: docs/architecture.md (exists) -->

## License

MIT — see [LICENSE](LICENSE).
