# Working in this repo

wrq is one queue for every job developers, agents, and CI need to run on a host: TLA+ checks (with tlx), Quint checks and container jobs such as test runs.
**Read first:** [System design](mdbook/reference/architecture.md#system-design) and [Vocabulary](mdbook/reference/glossary.md). Use the [book contents](mdbook/SUMMARY.md) to find detailed behavior by topic.

## 1. Think before coding

**Don't assume. Don't hide confusion. Surface tradeoffs.**

- State your assumptions explicitly. If uncertain, ask.
- If multiple interpretations exist, present them — don't pick silently.
- If a simpler approach exists, say so. Push back when warranted.
- If something is unclear, stop. Name what's confusing. Ask.

## 2. Simplicity first

**Minimum code that solves the problem. Nothing speculative.**

- No features beyond what was asked.
- No abstractions for single-use code.
- No "flexibility" or "configurability" that wasn't requested.
- No error handling for impossible scenarios.
- If you write 200 lines and it could be 50, rewrite it.

Ask: "Would a senior engineer say this is overcomplicated?" If yes, simplify.

## 3. Surgical changes

**Touch only what you must. Clean up only your own mess.**

- Don't "improve" adjacent code, comments, or formatting.
- Don't refactor things that aren't broken.
- Match existing style, even if you'd do it differently.
- If you notice unrelated dead code, mention it — don't delete it.
- Remove only imports/variables your changes made unused.

The test: every changed line should trace directly to the request.

## 4. Goal-driven execution

**Define success criteria. Loop until verified.**

- "Add validation" → "Write tests for invalid inputs, then make them pass."
- "Fix the bug" → "Write a test that reproduces it, then make it pass."
- "Refactor X" → "Ensure tests pass before and after."
- For multi-step work, state the plan up front with a verification checkpoint per step.

## 5. Use the project's words

**The vocabulary is [`mdbook/reference/glossary.md`](./mdbook/reference/glossary.md). Read it before naming anything.**

- Use its terms in code, comments, docs, tickets and commit messages. The `_Avoid_` words are banned: they are the ones that would cause a misreading here (`lane`, `worker`, `weight`, `budget`).
- A new concept gets a term there **in the same change** that introduces it; a renamed one is renamed there too.
- When you mean the place where two parts meet, say "boundary", "interface" or "where X plugs in". The owner dislikes the usual jargon for it, so ask if you are unsure which word that is.

---

## Workflow & gate

- **Prefer `wrq` for Rust tests**, including single tests and retries. `just ci test '<filter>'` queues the selected tests in a Linux container. If `wrq` isn’t set up or reachable, run the same filter locally with `just test -E '<filter>'` (requires `cargo-nextest`) and note the local run.
- **After non-trivial changes:**
  - With `wrq`: `just fmt` → `just ci gate` (includes Clippy and checks formatting). For Clippy alone, use `just ci clippy`.
  - Without `wrq`: `just clippy` → `just gate` → `just fmt`. The local gate needs host tools on `PATH`, including OpenSpec, GNU `timeout`, Node.js and `cargo-llvm-cov`.
- **Web UI:** `just dev` serves the UI against a fixture API; `just shots` captures screenshots in `tmp/shots/`.
- **Lints & gate:**
  - Workspace enforces `clippy::pedantic`, `unused = "deny"`, `unsafe_code = "deny"`, `missing_docs = "deny"`, and `RUSTFLAGS="-D warnings"`.
  - Hand-written Rust must pass CRAP (≤30), **≥90% per-function line coverage**, and `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --document-private-items`.
  - Generated code in `crates/wrq-api/src/generated/` and `ui/src/api/generated/` is produced directly from TypeSpec (`just api`) and excluded from CRAP/coverage.
  - The gate uses `--profile limits` (**5 s soft / 10 s hard**) and never touches a real Docker/Podman daemon. For [real-engine tests](mdbook/development/acceptance.md#tests-on-a-real-engine), set `WRQ_TEST_DOCKER_CONTEXT` to a separate disposable context and use `just e2e -E '<filter>'`.
  - Run `openspec validate --all --strict` when changing `openspec/`.

## Module structure

- **`lib.rs` and every `mod.rs` are import-only** (module declarations and re-exports; `main.rs` is the exception).
- **Organize by domain:** keep production code in domain subdirectories under `src/` (avoid flat `src/` directories) and UI code in `ui/src/{api,components,lib,pages}/`.
- **Concise module docs:** every production `.rs` file starts with a 2–4 line `//!` doc stating what it owns and how it works.
- **All tests live in `tests/`:** integration tests in `crates/<crate>/tests/`, `#[cfg(test)]` unit tests in `*/tests/` subdirectories (never flat beside production `.rs` files).
- **UI data layer (`ui/src/api/queries.ts`):** all React Query `useQuery`/`useQueries`/`useMutation` hooks live in `ui/src/api/queries.ts`; UI components/pages only render data and invoke hooks/mutations.
- **Single async runtime:** all async I/O shares `wrq_runner::io_runtime()` (thread-per-core); never nest Tokio runtimes (use `wrq_runner::block_on_io` when bridging sync code).
- **Tokio time in tests:** tests use Tokio's time tools (`#[tokio::test(start_paused = true)]` + `tokio::time::advance` for clock-driven logic, `wrq_runner::clock::sleep` / `sleep_blocking` for waits) rather than `std::thread::sleep` or wall-clock `SystemTime::now()`.

## Crates

- `wrq-api` — Generated Axum/client Rust code from TypeSpec specs in `contracts/{client,runner,peer}/`.
- `wrq-core` — Pure job model, ledger, placement and pool policies (no engine I/O).
- `wrq-runner` — Executes and observes admitted jobs on a host via the container engine API.
- `wrq-manager` — Global queue, placement, durable store and Axum HTTP service.
- `wrq-cli` — The `wrq` CLI binary and MCP server.

## Conventions

- All scratch files and `tee` logs live in `./tmp/` (git-ignored). Always use `set -o pipefail` with `tee`.
- Task runner is `just` (`just --list`). Search with `rg -n`, parse JSON with `jq`, bulk-edit with `gsed` (never BSD `sed`).
- **Commit or push only when asked.**
