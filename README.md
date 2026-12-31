# wrq

**One queue for every heavy job on your hosts** — TLA+ model checks (`tlx`), Quint model checks, and container / CI jobs — designed for AI coding agents and shared build machines.

`wrq` keeps a single admission ledger across your hosts so multiple agents, developers, and CI pipelines can submit builds, test suites, and formal verification runs without oversubscribing CPUs, memory, or disk.

## Highlights

- **Unified admission & placement:** topology-aware CPU pinning, a shared `tests` pool with idle-CPU lending/reclaim, and resource caps so concurrent runs never oversubscribe a host.
- **First-class formal verification:** TLA+ and Quint jobs with size classes (`small` / `medium` / `big`) and checkpoint/resume promotion alongside arbitrary Compose jobs.
- **Single-host or multi-host pool:** run one combined service on a build box, or attach remote job-hosts to a central `mgr` with a live web dashboard.
- **GitHub Actions, GitLab CI, Forgejo & Gitea:** runs self-hosted `wrq-ci` workflows through the same queue so CI and interactive agent/developer runs never fight over the same cores.
- **Built-in MCP & OIDC auth:** `/mcp` endpoint for AI agents and OIDC login (Google, GitHub, GitLab, or any OIDC provider) for the web UI, CLI, and MCP.

See the [wrq book](mdbook/SUMMARY.md) for user and operator documentation, [system design](mdbook/reference/architecture.md#system-design), and the [project vocabulary](mdbook/reference/glossary.md).

## Quick Start

### 1. Define jobs in `.wrq.toml`

Container jobs point at a Compose file (and optionally set `tools = true` to mount the host's cached toolchain volume populated from your project's `mise.toml` / `rust-toolchain.toml`, or use any project-specific image in Compose — see [`examples/compose-db/.wrq.toml`](./examples/compose-db/.wrq.toml)):

```toml
[jobs.test]
kind = "container"
compose = "docker.compose/test.yml"
service = "job"
command = ["test", "all()"]
cpus = 4
memory = "8GiB"
timeout = "15m"
tools = true
```

Model checks live right next to their specs (see [`models/host-contact/.wrq.toml`](./models/host-contact/.wrq.toml)):

```toml
[jobs.model-host-contact]
kind = "quint"
model = "host-contact.qnt"
module = "host_contact"
init = "init"
step = "step"
invariants = ["inv_safety"]
engine = "tlx"
size = "small"
timeout = "10m"
```

### 2. Submit and watch jobs

```sh
wrq run test                 # container jobs: submit and stream logs until exit
wrq submit test --json       # submit asynchronously
wrq ls                       # list running and queued jobs
wrq status                   # manager and host summary
wrq wait <id>                # attach to a running job
wrq cancel <id>              # cancel a queued or running job
```

#### TLA+ / Quint size limits and promotion workflow

TLA+ and Quint jobs always use `submit` + `wait` (never `run`) and pick a host-defined size class from `[sizes.<name>]` in `host.toml` (`small` → `medium` → `big`):

- **`small`** (example: 4 CPUs, 15 GiB RAM, 5m cap, 20 GiB disk) — default for fast feedback and catching shallow violations early.
- **`medium`** (example: 8 CPUs, 30 GiB RAM, 30m cap, 60 GiB disk) — deeper exploration once `small` runs out of time.
- **`big`** (example: 12 CPUs, 70 GiB RAM, 3h cap, 150 GiB disk) — full state-space checks.

When a check hits its time cap or is paused, `wrq` saves its checkpoint and reports state-queue growth so you can promote it without losing progress:

```sh
id=$(wrq submit model-host-contact --size small)
wrq wait "$id"

# Pause at the next checkpoint, or resume after hitting the size time cap:
wrq tla pause "$id"
wrq tla resume "$id" --size medium    # promotes to medium (or --size big) at the front of the queue
wrq tla resume "$id" --size big --timeout 2h --memory 64g

# Or restart at a smaller size from saved inputs:
wrq submit --from "$id" --size small
```

### 3. Run CI through `wrq` (GitHub Actions, GitLab CI, Forgejo, Gitea)

This repository's [CI](./.github/workflows/gate-main.yml) uses runner labels to select `wrq` (or `tags:` in `.gitlab-ci.yml`). To use the published job image in your own workflow:

```yaml
jobs:
  gate:
    runs-on: [wrq-ci, cpu-4, mem-8, priority-high]
    container:
      image: ghcr.io/martynovs/wrq-job:current
```

How CI labels and admission work:

- **`wrq-ci`** (`job_label` in `host.toml`) — opts the job into `wrq`; jobs without it are ignored.
- **`cpu-N` / `mem-N`** *(optional)* — requested CPUs and memory in GiB; defaults to `default_cpus` / `default_memory_gib` when omitted.
- **`priority-low`** *(optional)* — queues the job at priority `0` (below submitted container jobs at `100` and TLA/Quint jobs at `50`), so background post-push CI yields to interactive runs.
- **`priority-high`** *(optional)* — queues the job at priority `200` (above submitted container jobs at `100`), so urgent CI runs jump ahead of local submissions. Omit both for the forge's default CI priority (`50` for GitHub/GitLab/Gitea; `200` by default for Forgejo).
- **Execution flow:** `wrq` polls each configured forge, checks actor/branch eligibility, admits the job through the same ledger as local runs, launches a locked single-job ephemeral runner (enforcing CPU, memory, and volume policies), verifies the job outcome from the forge API, and cleans up the ephemeral runner.

See [`examples/mgr-host/host.toml`](./examples/mgr-host/host.toml) for host configuration.

## Examples

- **Manager / single-host (`examples/mgr-host/`):**
  - [`host.toml`](./examples/mgr-host/host.toml) — host topology, memory/disk limits, GitHub/GitLab/Forgejo/Gitea CI configs, and OIDC auth using Podman secrets
  - [`wrq-serve.container`](./examples/mgr-host/wrq-serve.container) — Podman Quadlet for single-host manager + runner (`wrqd serve`)
  - [`wrq-manager.container`](./examples/mgr-host/wrq-manager.container) — Podman Quadlet for a multi-host pool manager (`wrqd manager`)
- **Pool job-host (`examples/job-host/`):**
  - [`host.toml`](./examples/job-host/host.toml) — execution host config
  - [`wrq-runner.container`](./examples/job-host/wrq-runner.container) — Podman Quadlet for a pool runner (`wrqd runner`)
  - [`wrq-watchdog.container`](./examples/job-host/wrq-watchdog.container) — optional job-host watchdog that kills orphaned job containers if `wrq-runner` crashes or loses contact with `mgr`
- **Project jobs (`examples/compose-db/`):**
  - [`.wrq.toml`](./examples/compose-db/.wrq.toml) — sample container + sidecar Compose job definitions

All Quadlets and sample host configs are also bundled inside the container image under `/usr/local/share/wrq/quadlets/`, so an external host can extract them without cloning the repo:

```sh
podman run --rm --entrypoint cat ghcr.io/martynovs/wrq:latest \
  /usr/local/share/wrq/quadlets/wrq-serve.container \
  > ~/.config/containers/systemd/wrq-serve.container
```

## Development

All tasks are driven via [`just`](https://github.com/casey/just) (`just --list`):

```sh
just ci clippy               # pedantic clippy + -D warnings via wrq
just ci test '<filter>'      # targeted nextest run via wrq
just ci gate                 # full gate: specs, Quint models, clippy, rustdoc, tests, CRAP (<=30), >=90% coverage, web UI
just api                     # regenerate Rust & TypeScript clients from TypeSpec contracts
just dev                     # run the Web UI locally against the fixture server
just fmt                     # cargo fmt --all
```

Real-engine end-to-end tests are isolated under the `e2e` nextest profile and run against an explicit disposable Docker/Podman context:

```sh
WRQ_TEST_DOCKER_CONTEXT=<disposable-context> just e2e
```

## License

[MIT](./LICENSE)
