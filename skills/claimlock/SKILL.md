---
name: claimlock
description: Keep documentation, agent instructions, and cross-service comments synchronized with code and configuration using ClaimLock typed AST anchors.
---

# ClaimLock Agent Workflow

Use `claimlock` whenever you refactor code/configs or write durable facts in documentation (`docs/`, `README.md`, `AGENTS.md`, `CLAUDE.md`) or cross-component code comments.

## 1. Before Refactoring a File or Symbol

Run reverse lookup to discover every document and comment that depends on the code or config you are about to change:

```bash
claimlock refs path/to/file.py#Symbol --format json
```

Read every returned `claim_text` before editing so you know which architectural invariants and docs must be updated alongside the code.

## 2. When Recording a New Fact or Invariant

Place a consumer-side anchor right next to the claim (never modify the target source file):

- Markdown / HTML / XML: `<!-- claimlock: path/to/file.py#symbol (slice) -->`
- MDX (`.mdx`): `{/* claimlock: path/to/file.py#symbol (slice) */}`
- Python / YAML / TOML / Shell / Dockerfile / `.env`: `# claimlock: path/to/file.py#symbol (slice)`
- JS / TS / Go / Rust / Java / Protobuf: `// claimlock: path/to/file.py#symbol (slice)`
- SQL / Lua: `-- claimlock: path/to/file.sql (slice)`

Pick the **smallest slice** that proves the claim (minimizes false positives):

| Slice | Use when the claim states... |
| :--- | :--- |
| `exists` | A file, symbol, config key, or doc section exists. |
| `signature` | Function/method/class/struct contract (parameters, types, decorators, fields). |
| `value` | Exact value of a constant, variable, type alias, or config key (default for config keys). |
| `deps` | Which libraries, modules, or methods a file or symbol depends on / calls. |
| `body` | Exact normalized implementation, config subtree, or Markdown section (default otherwise). |

Selector tips:
- **Multi-repo mounts (`[repos]`):** Configure sibling/submodule repositories in `.claimlock.toml` (`[repos] api = "../api-repo"`) and reference targets with `@alias/path#selector` (override paths in CI via `CLAIMLOCK_REPO_<ALIAS>`).
- **Targeted dependency checks:** Prefer `[dep="pkg"]` / `[dep~="regex"]` (`file.rs#[dep="pubgrub"] (exists)`, `file.py#[dep="starlette.responses"] (deps)`, `file.rs#run[dep="dotenvy"] (exists)`) over whole-file `(deps)` when asserting a specific dependency so unrelated import churn never triggers false positives.
- **Parameter & member selectors:** Bind individual parameters or fields directly instead of locking large signatures: Python (`app.py#FastAPI.__init__.docs_url (value)`), TS/JS including destructured defaults (`format.ts#formatPath.separator (value)`, `client.ts#Client.request.timeout (value)`), Rust struct fields & enum variants (`cfg.rs#Config.timeout_ms (signature)`, `status.rs#Status::Ok (value)`), and Go struct fields (`server.go#Config.Timeout (signature)`).
- **Rust `::` & trait impls:** Use `.` or `::` (`EnvVars::API_URL`, `ImplName::FromStr::from_str`), or bare `#Type.method` / `#Type::method` when only one trait impl defines the method.
- **YAML / TOML / JSON / XML lists & dotted keys:** Prefer stable predicates (`steps[id="coverage-html"].with.path`, `steps[name="Set up Bun"].uses`, `dependency[artifactId="junit"].version`, `dependency-groups.dev[~="^prek\\b"]`) over positional `[0]` indices so inserting/reordering list items never causes false positives. XML/Maven dotted keys work both unquoted (`pom.xml#project.properties.maven.compiler.release`) and bracketed (`["maven.compiler.release"]`).
- **JS/TS default & barrel re-exports:** Bind `export default ...` via `#default` (`frontend/vite.config.ts#default (body)`), and named/aliased/namespace re-exports (`export type { A as B } from './mod'`, `export * as Ns from './mod'`) directly by exported name (`index.ts#B (signature)` or `(deps)`).
- **Java overloads / field-method collisions:** Disambiguate with parameter types (`Gson.fromJson(Reader, Type)`, `Gson.excluder()`) or use `(exists)` on the bare name when only symbol presence matters.

Then register the new anchor in `claimlock.lock`:

```bash
claimlock lock
```

`claimlock lock` adds `UNLOCKED` bindings and prunes `ORPHAN` entries. It **never** overwrites `STALE` bindings.

## 3. Before Committing or Reporting Done

Verify every claim against the current working tree:

```bash
claimlock check --format json
```

For each reported issue:

- **`STALE`**: Read `claim_text` and `diff`. If the claim is now inaccurate, update the prose or comment first. Only after verifying the text matches reality, run:
  ```bash
  claimlock confirm <source_file> --target <target>
  ```
  Never blindly run `claimlock confirm --all` without inspecting every diff.
- **`BROKEN` / `AMBIGUOUS_TARGET` / `INVALID_TARGET`**: Fix or remove the anchor, then re-run `claimlock lock`.
- **`DUPLICATE_BINDING`**: Add a distinct `id=<slug>` to disambiguate intentional duplicates or remove the duplicate anchor, then re-run `claimlock lock`.
- **`UNSUPPORTED_SLICE`**: Change the `(slice)` modifier to a slice supported by that target type and selector, then re-run `claimlock lock`.
- **`UNLOCKED` / `ORPHAN`**: Run `claimlock lock` to synchronize `claimlock.lock`.
