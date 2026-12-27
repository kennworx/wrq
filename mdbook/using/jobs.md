# Jobs, Models & Checkpoints

Every unit of work in `wrq` is a **job** with a built-in kind (`container`, `tla`, or `quint`), a numeric priority, source metadata (project, worktree, branch, and owner label), and a resource quota.

## Container jobs

A container job is a Compose project declared in `.wrq.toml`. The client filters the working tree with git ignore rules and `.dockerignore`, uploads a compressed archive (recording both `archive_sha256` and `source_tree_sha256` as a **source archive receipt**), and the runner unpacks it as the build context on the execution host.

At launch, `wrq` generates a **Compose override** that:
- pins every service (main service and sidecars) to the admitted `cpuset` and enforces the shared CPU and memory **job quota**;
- attaches `wrq.*` management labels (`wrq.managed=true`, `wrq.job`, `wrq.host`, `wrq.runner`, `wrq.kind`, `wrq.source`) so orphan sweeps and cleanup find every container, network, and volume by label;
- rejects bind mounts of the job tree, validates literal `tmpfs` sizes (added to the job's memory quota as a **tmpfs reservation**), and requires both job-file consent and host `allow_privileged = true` for privileged services.

Jobs may also declare `[images.<name>]` base images (built on demand before admission, versioned by Dockerfile and literal `COPY`/`ADD` inputs) and `env = { ... }` overrides (reserving `WRQ_*`, `DOCKER_*`, `HOME`, and `PATH`).

### Outcomes and exit codes

| Outcome | CLI exit code | Meaning |
|---|---|---|
| `passed` | `0` | Main container or model check succeeded |
| `failed` | container code | Non-zero exit code from the job |
| `paused` | `75` | TLA+ or Quint job reached its time cap with a retained checkpoint |
| `timeout` | `124` | Container job exceeded its time cap and was stopped/killed |
| `cancelled` | `130` | Job was cancelled by its owner or foreground lease expiry |
| `oom` | `137` | Killed by its memory limit (Docker `OOMKilled` or kernel cgroup `oom_kill`) |
| `error` | `70` | Host, runner, or `wrq` fault |

## TLA+ and Quint model checking

TLA+ and Quint jobs share one unified image (`ghcr.io/martynovs/wrq-model-check:<tag>`) and run under the in-container **supervisor** (`wrq exec`), which enforces time caps, streams level curves and ETA estimates, and writes structured attempt facts.

- **Sizes:** `small` (4 CPUs, 20 GiB, 5 m), `medium` (8 CPUs, 45 GiB, 30 m), and `big` (16 CPUs, 90 GiB, 3 h), configurable per host. When omitted, start size is inferred from the last complete run's duration in run history, defaulting to `small`.
- **Quint:** runs patched upstream `quint verify --emit-dir` as an in-container prepare step, emitting a self-contained TLA+ directory checked by `tlx` (default) or TLC. The optional `must_fail` field asserts a specific violated invariant (`q_inv_<Name>`) or temporal property.
- **Checkpoints and resume:** reaching the time cap pauses the run at a checkpoint rather than killing it, returning exit code `75` and a ready-to-run `wrq tla resume` command. Resuming recovers the search state, accumulated running time, level series, and Quint emitted files. Because TLC only recovers with the exact thread count that wrote the checkpoint, a TLC resume holds its checkpoint CPUs and refuses a `--size` with a different CPU count (`--timeout` and `--memory` remain adjustable).

#### `jobs.tla-resume`

A paused or out-of-memory TLA+ or Quint job resumes from its retained checkpoint ahead of normal queue order; a TLC checkpoint preserves its original CPU count and refuses a `--size` with a different CPU count, while running, queued, or container jobs cannot be resumed.

## Shared tools volume

Container jobs with `tools = true` and Forgejo/GitHub CI jobs mount the host's persistent `wrq-tools` volume at `/opt/wrq/tools`. Each project isolates its `mise` state and Rust homes under `/opt/wrq/tools/projects/<project>` (`WRQ_TOOLS_PROJECT`). `wrq-tools-exec` validates the namespace and invokes `wrq-tools-install` under a per-namespace `flock` with completion verification so concurrent jobs never race on toolchain installation.

#### `jobs.tools-lock`

Shared tools volume installations serialize per tools namespace under `flock` with completion verification, preventing concurrent CI or container jobs from corrupting or observing half-installed toolchains.

## Attempt identities and ledger ownership

Jobs run as **sibling containers** that survive a `wrq-runner` restart. On startup, the runner enters the `Recovering` state and reconciles every admitted attempt idempotently from its inspected containers and durable attempt files. Every attempt carries a unique, monotonically advancing identity committed before admission so late replies, retries, and orphan sweeps can never double-start a job or delete another attempt's resources.

#### `jobs.ledger-ownership`

Durable attempt identities and ledger ownership prevent double-starts, stale completion reports, and cross-attempt resource cleanup races across manager and runner restarts.
