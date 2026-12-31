# Introduction

Imagine you have a fast Linux server—or a small fleet of them—shared by developers, coding agents, and CI. On any given afternoon, three very different kinds of work land on that hardware at the same time:

- **Test suites and builds** launched by developers or agents from local worktrees.
- **CI jobs** triggered by pushes and pull requests on a [forge](reference/glossary.md#forge).
- **Formal model checks** ([TLA+](https://lamport.azurewebsites.net/tla/tla.html) with [tlx](https://github.com/tlaplus-x/tlx) or [TLC](https://github.com/tlaplus/tlaplus), and [Quint](https://quint-lang.org/)) that want 8–16 dedicated cores and 45–90 GiB of memory for anywhere from a few minutes to several hours.

If you run all of those directly on Docker or Podman, they fight blindly over the same CPUs and RAM. A burst of CI jobs starves a deployment test into timing out; a heavy model check pushes the host into swap or gets OOM-killed hours into a search; and nobody can tell what is running or why everything is slow.

**wrq** solves this by putting **one shared queue** in front of every job on your host or fleet.

## How a host shares its hardware

Instead of treating all cores as one undifferentiated pile, each `wrq` host divides its CPUs into three clear roles:

1. **Always-free cores (the reserve).** A few CPU cores are left out of scheduling completely so the Linux kernel, Podman/Docker, and `wrq` itself always stay responsive, even under heavy load.
2. **Cores preferred for model checking (TLA CPUs).** TLA+ and Quint checks are sensitive to contention and memory pressure, so `wrq` gives them priority on these cores, pinning each running check to its own exclusive cores and reserving its full memory limit up front.
3. **Shared cores for containers and CI (the tests pool).** Test runs, builds, and CI jobs are bursty—they rarely peg all of their requested cores for the entire run. `wrq` places them together in a shared pool where each container gets the pool's cores plus its own hard CPU and memory ceiling.

That raises an obvious question: *what happens when no model check is running—do the TLA CPUs just sit idle?*

No. When no TLA+ or Quint job is waiting, `wrq` can temporarily lend those idle cores to container and CI jobs as a second shared pool—called **the lent pool**. The moment a model check arrives and needs those cores, `wrq` smoothly moves the running containers back onto the tests pool without killing or restarting them (**reclaim**), then hands the clean, exclusive cores to the model check.

## Two binaries: `wrq` and `wrqd`

`wrq` ships as two small binaries:

- **`wrq`** is the client CLI that developers and coding agents install on their laptop or workstation (`wrq run`, `wrq submit`, `wrq wait`, `wrq status` and `wrq tla resume`).
- **`wrqd`** is the server daemon shipped in `ghcr.io/martynovs/wrq:latest` for your Linux hosts. The same binary runs in three roles: the **manager** (`wrqd manager`), the **runner** (`wrqd runner`), and the **watchdog** (`wrqd watchdog`).

## From one machine to a fleet

You can start on a single host, then add more machines without changing how developers submit work:

- **One manager (`wrqd manager`, or `mgr`)** owns the global queue, decides which host runs each job, polls your Git forges for waiting CI jobs, and serves the HTTP API and embedded Web UI.
- **One or more runners (`wrqd runner`)** run on execution hosts, connect outbound to the manager—over direct QUIC on a LAN, or over NAT-traversing `iroh` for remote and cloud VMs—and execute jobs as labeled sibling containers on Podman or Docker.
- **Optional peer sites** let two independent `wrq` managers share spare capacity over `iroh` without exposing private tokens, worktrees, or host details.

## What `wrq` runs

| Job kind | What it is | How `wrq` handles it |
|---|---|---|
| **Container** | Any Compose project declared in `.wrq.toml` | Packs your git-filtered working tree, applies a generated cpuset/quota override, streams logs, and cleans up every container, network, and volume by label |
| **TLA+** | A TLA+ specification checked with `tlx` (default) or TLC | Runs under an in-container supervisor (`wrq exec`), tracks state-space progress and ETA, caches verdicts by content, and pauses cleanly at its time cap with a resumable checkpoint |
| **Quint** | A Quint model compiled via `quint verify --emit-dir` and checked by `tlx` or TLC | Inherits TLA+ sizing, checkpoints, pause/resume, progress curves, and content-addressed caching |
| **Forge CI** | Waiting workflow jobs on a configured forge | Launches a single-use runner in the tests or lent pool behind a filtering container API proxy |

## Reading this handbook

- **Using wrq** — start here if you submit or monitor jobs:
  - [Quick start](using/quick-start.md) — define a job, submit it, follow its progress and connect CI.
  - [CLI, MCP & Web UI](using/client-and-ui.md) — CLI commands, [exit codes](using/cli-commands.md#outcomes-and-exit-codes), the manager's MCP server and the embedded Web UI.
  - [Jobs, Models & Checkpoints](using/jobs.md) — writing container jobs, TLA+/Quint sizes and checkpoints, and the shared tools volume.
- **Operating wrq** — start here if you run a host or pool:
  - [Bring up a job host](operating/job-host-operator.md), [operate a pool](operating/pool-operator.md) or [manage state and restarts](operating/state-and-restarts.md).
  - [Scheduling & Pools](operating/scheduling.md) — how CPU sets, priorities, warmup, history/load admission, lent-pool reclaim, and overload freeze work.
  - [Manager ↔ Runner & Iroh](operating/mgr-and-runners.md) — LAN QUIC, `iroh` setup for remote/cloud hosts, fenced placement leases, watchdogs, and image sweeps.
  - [Manager ↔ Manager (Peer Sites)](operating/peer-sites.md) — connecting two managers over `iroh` for cross-site work stealing.
  - [Forges & CI](operating/forges-and-ci.md) — polling for workflow jobs, sizing labels and the filtering container API proxy.
- **Development** — [job image probes](development/generic-image.md), [acceptance checks](development/acceptance.md) and [Web UI](development/ui-requirements.md).
- **Formal models** — [check a model and read its results](https://github.com/martynovs/wrq/blob/main/models/README.md).
- **Reference**
  - [Architecture](reference/architecture.md) — C4 system context, container, networking, and component diagrams generated from [`architecture/wrq.c4`](https://github.com/martynovs/wrq/blob/main/architecture/wrq.c4), plus the [interactive LikeC4 viewer](c4/).

[`anchr`](https://github.com/martynovs/anchr) cards link a requirement to its [architecture owner](reference/architecture.md#system-design) and its evidence. **Recorded** links point to a model, contract or scripted check. They are not test results. **Not evaluated** means the book has no result for a linked test. See [Acceptance checks](development/acceptance.md) for how to run the checks and the [Glossary](reference/glossary.md) for definitions.
