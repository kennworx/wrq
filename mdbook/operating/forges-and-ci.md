# Forges & CI

The `wrq` manager integrates directly with Git forges so CI jobs share the same ledger, CPU pools, and observability as developer and agent runs—without running idle long-lived CI daemons that bypass scheduling.

## Supported forges

Each configured `[forges.<name>]` entry on the manager selects a waiting-jobs poller and ephemeral runner lifecycle through the forge adapter layer:

| `kind` | Forge | Ephemeral runner |
|---|---|---|
| `github` | GitHub Actions | GitHub Actions JIT runner (single-use) |
| `gitlab` | GitLab CI | `gitlab-runner run-single` |
| `forgejo` | Forgejo Actions | `forgejo-runner one-job` |
| `gitea` | Gitea Actions | `act_runner` one-job |

Forge API tokens and runner registration secrets live **only on the manager** (for example Podman secrets mounted under `/run/secrets/`). Runners never poll forges and never hold forge API tokens.

## Polling and idempotent claiming

On each poll round, the manager reads waiting workflow jobs from the forge API and enqueues them as scheduled container jobs. Once a runner finishes and cleans up, the manager releases the ledger reservation and fetches the authoritative forge job conclusion outside the scheduler loop (preserving local `oom` and `timeout` outcomes). If a queued job disappears from a complete poll, it is withdrawn and may requeue under the same id if it reappears later; an admitted or explicitly cancelled job cannot.

#### `ci.forge-claim`

Forge pollers claim waiting CI jobs idempotently, releasing reservations on completion and allowing withdrawn queued jobs to requeue without double-launching or leaking capacity.

## Pool-wide CI placement

To allow CI jobs to schedule onto **any** eligible runner in the pool (`pve1`, `pve2`, `pve3`, or elastic hosts) without requiring host-local secret or certificate files on every runner:
- the manager snapshots the forge registration bytes and optional CA certificate PEM into the job request (`SecretBytes`, redacted in `Debug` output);
- the selected runner materializes scoped temporary registration/config files for the one-job launch, writes a world-readable `ca.crt` into the attempt's placement directory for both the runner and child workflow containers, and cleans all of them up on exit or failure.

#### `ci.pool-placement`

Forgejo CI jobs carry snapshotted registration bytes and inline CA certificate PEM from the manager so any eligible runner in the pool can execute them without host-local forge secrets or certificate files.

## Sizing and priority labels

Workflow `runs-on` labels (or GitLab job tags) declare the job's resource profile and scheduling hints against host-configured allowlists:

| Label | Effect |
|---|---|
| `cpu-N` | Requests `N` CPUs from the configured set (e.g. `1, 2, 4, 8, 16`) |
| `mem-N` | Requests `N` GiB memory from the configured set (e.g. `2, 4, 8, 16, 32`) |
| `priority-high` | Queues at priority `200` (ahead of normal submitted jobs) |
| `priority-low` | Queues at priority `0` (background) |
| `freeze-ready` | Opts the CI job into load-freeze eligibility |

Omitting `cpu-N` or `mem-N` falls back to the forge's default profile (e.g. 4 CPUs, 8 GiB). Unknown values, duplicates, or malformed `freeze-ready` labels are rejected fail-closed so misconfigured workflows cannot silently grab undeclared resources.

#### `ci.sizing-labels`

Workflow `runs-on` labels select configured CPU and memory profiles (`cpu-N`, `mem-N`), adjust queue priority (`priority-high`, `priority-low`), and reject malformed or duplicate `freeze-ready` labels fail-closed.

## Filtering container API proxy

Ephemeral CI runners spawn nested workflow, service, and `docker://` action containers. Rather than exposing the raw host Podman/Docker socket, `wrq-runner` exposes a **filtering container API proxy** per attempt:
- injects `wrq.managed=true`, `wrq.component=ci-task`, `wrq.job`, `wrq.host`, and `wrq.runner` cleanup labels onto every container the CI runner creates;
- enforces the job's admitted `cpuset` (synchronized with live lent-pool reclaim moves) and CPU/memory quotas on both existing and newly created workflow containers;
- validates mounts against the host policy and delivers the attempt's scoped CA certificate path into workflow containers.

#### `ci.container-proxy`

The runner's filtering container API proxy enforces admitted cpusets and resource quotas on both the ephemeral CI runner and every workflow/service container it spawns, and writes scoped CA certificates for job containers.
