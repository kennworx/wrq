# Client, API & Web UI

Developers, agents, and operators interact with `wrq` through three interfaces backed by the same manager state: the `wrq` CLI, the read-only `wrq mcp` server, and the embedded React Web UI.

## CLI commands and ownership

| Command | Behavior |
|---|---|
| `wrq run <job>` | Submits a container job and follows its stdout/stderr in the foreground; interrupting cancels the job |
| `wrq submit <job>` | Enqueues a container, TLA+, or Quint job and prints its job id (plus `source_archive_receipt` with `--json`) |
| `wrq wait <id>` | Follows a live job (or replays with `--replay`) and returns its exit code; interrupting **never** cancels the job |
| `wrq status [id]` / `wrq ls` | Inspects queue position, memory/CPU blockers, expected start, and ended jobs (`--all` across worktrees, `--json` for scripts) |
| `wrq cancel <id>` | Cancels a queued or running job in the owning worktree (or cross-worktree with `--manager-credential`) |
| `wrq tla resume <id>` | Puts a paused or OOM TLA+/Quint job first in the queue and recovers its checkpoint (`--size`, `--timeout`, `--memory`) |
| `wrq hosts` | Shows pool hosts, CPU sets, pool load, disk/memory headroom, image hygiene, and live peer queues |

Queue reads are open, while mutations (`cancel`, `pause`, `resume`, `priority`) are scoped to the submitting worktree unless authorized with a file-backed **manager credential**.

### Foreground lease and reconnect

A `wrq run` client owns and renews a **foreground lease** over HTTP (`/api/v1/client/lease`) or Docker exec fallback. If the manager restarts or the network blips, the client reconnects for up to 10 minutes and resumes log streaming from its last acknowledged **log cursor** / **replay cursor** without duplicating lines. If the client vanishes past the lease window, the manager cancels the orphaned foreground job with an explicit note.

#### `client.foreground-lease`

`wrq run` renews a foreground lease for its job and cancels its own job on interrupt, while `wrq wait` never cancels on interrupt and mutations remain scoped to the owning worktree unless authorized with a manager credential.

## TypeSpec API contracts

All wire types and HTTP routes for client, runner, and peer communication are defined in TypeSpec under `contracts/{client,runner,peer}/` and generated via `just api` into:
- `crates/wrq-api/src/generated/` (Rust Axum server extractors/routers and typed HTTP client), and
- `ui/src/api/generated/apiClient.ts` (TypeScript client consumed by React Query hooks in `ui/src/api/queries.ts`).

Generated code is kept in lockstep with the specs and excluded from hand-written CRAP/coverage metrics.

#### `client.api-contracts`

Client, runner, and peer wire contracts are generated directly from TypeSpec definitions in `contracts/` (`just api`), keeping Rust Axum routes, the Rust client, and the TypeScript UI client in lockstep.

## MCP server (`wrq mcp`)

For manager and planning agents, `wrq mcp` exposes a read-only Model Context Protocol server over stdio backed by the manager's HTTP API (`WRQ_URL`): `wrq_status`, `wrq_hosts`, `wrq_job`, `wrq_log`, and `wrq_history`. It performs no mutations—all job submission and lifecycle controls remain in the CLI.

## Embedded Web UI

The manager embeds and serves the React dashboard alongside `/api/v1/`:
- **Queue & Peer Views:** running jobs with live CPU sparklines, waiting jobs with exact blockers, fresh/stale peer queues, and active steal placeholders.
- **Job Detail & Windowed Log Viewer:** handles logs of hundreds of thousands of lines smoothly via server-side log windows and search, live tailing, step jump links, service filters for sidecars, and a TLA/Quint progress panel with level curves and size-aware resume forms.
- **Hosts & Stats:** per-host CPU set allocation (reserve / TLA / general), 10 s & 60 s pool loads, memory, disk floor, NVMe write rate, image sweep breakdown, and historical run figures.

#### `ui.peer-views`

The embedded React Web UI renders fresh and stale peer queues alongside active steal placeholders from the manager's generated HTTP API.
