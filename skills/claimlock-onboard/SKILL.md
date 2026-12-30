---
name: claimlock-onboard
description: Use when adopting ClaimLock in an existing repository that does not yet have claimlock.lock, onboarding legacy documentation, AGENTS.md/CLAUDE.md, or cross-service code comments to ClaimLock, or configuring .claimlock.toml and initial anchors from scratch.
---

# ClaimLock Repository Onboarding

## Core Rule

**NEVER bind or lock a claim before verifying it against live code or configuration.**

Violating the letter is violating the spirit: `claimlock` detects drift *after* locking, so locking an unverified or false legacy claim freezes a lie into `claimlock.lock` as baseline truth.

## Workflow

### 1. Preflight and Scope
1. Run `claimlock --version`. If missing, stop and report the blocker — do not guess `.claimlock.toml` syntax.
2. Run `claimlock init --agent-skill` first to scaffold canonical `[scan]` / `[check]` config, empty `claimlock.lock`, and the daily `claimlock` skill (never clobbers existing files).
3. In large repos (>15 docs), onboard high-value files first (`AGENTS.md`, `CLAUDE.md`, `README.md`, core `docs/`, key cross-service comments) in batches rather than rushing an unverified bulk pass.

### 2. Configure `.claimlock.toml` Excludes
Keep `[scan].include = ["**/*"]` and `respect_gitignore = true`. **Never** narrow `include` to current extensions — future languages would be silently skipped.

Configure targeted `[scan].exclude` globs only for non-live surfaces (setting `exclude` in `.claimlock.toml` replaces the built-in defaults, so retain `**/*.min.js`, `**/*.min.css`, and `**/*.bundle.js` when customizing it):
- Immutable historical records (`docs/adr/**` or superseded ADRs)
- Test fixtures / synthetic samples (`tests/fixtures/**`)
- Generated docs, archives, or vendor snapshots

Do **not** exclude `.agents/**` or `.claude/**` to dodge skill examples — ClaimLock ignores fenced code blocks and inline backticks.

### 3. Inventory and Verify Claims
Check three surfaces: (a) docs (`README.md`, `docs/**`), (b) agent rules (`AGENTS.md`, `CLAUDE.md`), and (c) polyglot comments stating cross-component contracts. Read every live target first and classify:

| Bucket | Condition | Action |
| :--- | :--- | :--- |
| **Verified** | Live code/config matches claim. | Add consumer-side anchor. |
| **Unambiguously stale** | Contradicts code AND ground truth is proven (e.g., superseded ADR, removed lib). | Never lock as-is. Fix prose (with approval if scope is read-only), then bind. |
| **Ambiguous contradiction** | Contradicts code/config with no proof which side is right (e.g., `30s` doc vs `45s` YAML). | Do **not** guess, edit, or lock. Leave unbound and ask the user. |
| **Skip** | Marketing copy, TODOs, historical ADRs, fenced examples, boilerplate. | Leave untouched. |

### 4. Place Consumer-Side Anchors
Add directives strictly on the **consumer side** next to the claim. **Never** add unrequested reverse anchors into pure target files that make no claim of their own (only make locks bidirectional if both files already assert a contract or the user explicitly asks).

Pick the smallest slice that proves the claim:

| Claim asserts... | Slice |
| :--- | :--- |
| File, symbol, config key, or heading exists | `exists` |
| Parameters, return types, fields, or decorators/attributes (e.g., `@lru_cache`) | `signature` |
| Constant, variable, or config value (default for `.json`/`.yaml`/`.toml`/`.xml`/`.env`/`.env.*` keys) | `value` |
| Imported modules or called functions/methods | `deps` |
| Specific internal logic or string literal in a function | `body` (or pair with config `value`) |

Prefer stable selectors when binding cross-repo mounts, dependencies, parameters/fields, Rust traits, lists, XML configs, JS/TS exports, or overloaded APIs:
- Across multiple repositories (siblings or git submodules), declare `[repos]` aliases in `.claimlock.toml` and anchor with `@alias/path#selector` (override paths in CI with `CLAIMLOCK_REPO_<ALIAS>`).
- For specific library/package dependency claims, use `[dep="pkg"]` or `[dep~="regex"]` with `(exists)` or `(deps)` (`provider.rs#[dep="pubgrub"] (exists)`, `responses.py#[dep="starlette.responses"] (deps)`, `run.rs#run[dep="dotenvy"] (exists)`) rather than locking every unrelated import in the file.
- Bind individual parameters, struct fields, or enum variants directly instead of locking whole classes/structs/constructors: Python (`app.py#FastAPI.__init__.docs_url (value)`), TS/JS including destructured defaults (`format.ts#formatPath.separator (value)`, `client.ts#Client.request.timeout (value)`), Rust (`cfg.rs#Config.timeout_ms (signature)`, `status.rs#Status::Ok (value)`), and Go (`server.go#Config.Timeout (signature)`).
- In Rust, both `.` and `::` paths work (`EnvVars::API_URL`, `ImplName::FromStr::from_str`), and unambiguous trait-impl methods resolve via `#Type.method` / `#Type::method`.
- In `.mdx` files, use JSX comments `{/* claimlock: ... */}` rather than HTML comments `<!-- ... -->`.
- In YAML/TOML/JSON/XML lists, use keyed or regex predicates (`steps[id="coverage-html"].with.path`, `steps[name="Set up Bun"].uses`, `dependency[artifactId="junit"].version`, `dependency-groups.dev[~="^prek\\b"]`) instead of brittle positional `[0]` indices. Maven/XML dotted keys work unquoted (`pom.xml#project.properties.maven.compiler.release`) or bracketed.
- In JS/TS, bind default exports (`export default defineConfig(...)`, `export default function()`, `export { foo as default }`) using `#default`, and named/aliased/namespace re-exports (`export type { A as B } from './mod'`, `export * as Ns from './mod'`) directly by exported name.
- In Java, disambiguate overloaded methods/constructors or field-method collisions with parameter types (`Gson.fromJson(Reader, Type)`, `Gson.excluder()`), or use `(exists)` when checking presence only.

```markdown
Order events publish to `orders.v1`.
<!-- claimlock: backend/handler.py#ORDERS_TOPIC (value) -->
```

```go
// Must match backend orders topic name in Python.
// claimlock: backend/handler.py#ORDERS_TOPIC (value)
const OrdersTopic = "orders.v1"
```

### 5. Dry-Run, Lock, and Audit Snapshots
```bash
claimlock status          # List all discovered directives repo-wide
claimlock lock --dry-run  # Verify target resolution before writing
claimlock lock            # Write baseline claimlock.lock
```
(`claimlock refs <target>` requires a `<target>` argument for targeted reverse lookup — use `claimlock status` for repo-wide listing.)

**Audit `claimlock.lock` snapshots:** inspect each `snapshot` field to confirm the slice actually proves the claim (e.g., if `(deps)` omits `"sqs"`, add the config `(value)` anchor or use `(body)`, then re-lock).

Finish with `claimlock check --strict` (exit `0`). Never run `claimlock confirm` during initial onboarding.

### 6. Wire Automation
Configure or offer `.pre-commit-config.yaml` (`claimlock-check`) and CI (`claimlock check --strict`), and add a one-line reminder in `AGENTS.md`/`CLAUDE.md` to use the `claimlock` skill (`claimlock refs` before refactors, `claimlock check` before committing).

## Required Onboarding Report

End every onboarding run with:
1. **Verified & Locked**: file, claim, target, slice.
2. **Drifted / Needs Decision**: each stale or ambiguous contradiction (doc vs code), confirming it was NOT locked.
3. **Excluded & Skipped**: `.claimlock.toml` excludes and intentionally unbound items.
4. **Verification & Automation**: `claimlock check --strict` output + skill/pre-commit/CI status.

## Rationalizations to Reject

| Excuse | Reality |
| :--- | :--- |
| "Tech lead reviewed docs recently — skip checking code." | Reading the target takes seconds; prose reviews miss drift. |
| "Lock everything as-is for green CI today; fix docs later." | Locking false claims makes `claimlock check` report `OK` on lies. Leave them unbound and report them. |
| "Narrow `include` to `*.md`/`*.py` to stay clean." | Keep `[scan].include = ["**/*"]`; extension lists silently miss new languages. |
| "Add a reverse anchor in the producer file just in case." | Pure target files stay untouched; use `claimlock refs` before refactors. |
| "Code says `45` and docs say `30` — I'll update docs to `45`." | Without proof (e.g., ADR), code could be the bug. Ask before editing or locking. |

## Red Flags — Stop and Re-Check
- Running `claimlock lock` without reading every target first.
- Editing a pure target source file that contains no claim comment.
- Changing `[scan].include` away from `["**/*"]`.
- Guessing which side of a contradiction is truth without evidence.
- Skipping `snapshot` inspection in `claimlock.lock` after locking.
