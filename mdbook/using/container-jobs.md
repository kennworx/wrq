# Container jobs

A container job runs a Compose project or a single image. It always runs, even if an earlier submission used the same inputs. See [declaring a base image](job-base-images.md) for shared builds, and [privileged jobs](privileged-jobs.md) for service and host consent.

## Project and inputs

The client filters the working tree with git's rules (`git ls-files --cached --others --exclude-standard`) and the project's `.dockerignore` (wrq implements the matching), then uploads a compressed archive. The [source archive receipt](../reference/glossary.md#jobs-inputs--lifecycle) records `archive_sha256` and `source_tree_sha256`. The size cap is configurable. Only sources travel: the runner unpacks the archive and builds on the host's own daemon. The client can disconnect or use another architecture.

#### `jobs.container-request`

A Compose declaration must name the kind, Compose file and main service and specify CPUs, memory and a timeout. The host clamps a timeout above its cap.

#### `jobs.project-name`

The runner chooses a free Compose project name even when job IDs share a prefix and reuses the saved name after a restart.

#### `jobs.compose-directory`

The job file names the Compose file relative to the job tree root. Compose resolves `.env`, `extends` and relative build contexts from the Compose file's own directory.

#### `jobs.model-compose`

TLA+ and Quint instead write their generated Compose file in the attempt directory, leaving the shared tree untouched and keeping its root as the project directory.

#### `jobs.service-set`

wrq follows dependencies, links, `volumes_from` and shared service namespaces from the main service. It refuses sidecars outside this set and unsupported Compose `include` files rather than skipping validation.

#### `jobs.resource-labels`

wrq labels the resources it creates with `wrq.managed`, `wrq.job`, `wrq.host`, `wrq.runner`, `wrq.kind` and `wrq.source`, without relabelling external resources.

#### `jobs.project-cleanup`

However the attempt ends, the runner removes its labelled per-run resources and leaves persistent caches and other jobs' resources intact.

## Quotas and outcomes

#### `jobs.sidecar-caps`

Sidecars share the job's quota without adding to it. A sidecar can omit its limits or declare CPU and memory caps no higher than the job's limits.

#### `jobs.cpu-quota`

wrq pins every started service to the job's CPU set and limits their combined CPU time to the job's quota.

#### `jobs.memory-quota`

wrq ends the job as `oom` if its services together exceed the memory quota, even if each stays below it. Reclaimable clean file cache does not count toward that decision.

#### `jobs.timeout`

When a running container job reaches its timeout, the runner requests a stop, allows a grace period and kills services that remain running.

#### `jobs.container-exit`

For an ordinary completion, the main service's exit code determines the result: zero passes and nonzero fails with that code. A created but never started container cannot pass. The finish time, not the poll time, determines whether the job finished in time.

#### `jobs.container-oom`

An engine OOM flag or retained kernel OOM evidence from any service makes the result `oom` unless a recorded stop reason takes precedence. Exit 137 alone is a failure, not proof of OOM.

For the result returned by `wrq run` or `wrq wait`, see [Outcomes and exit codes](cli-commands.md#outcomes-and-exit-codes).

## Mounts and outputs

#### `jobs.volumes`

The runner resolves persistent volumes by Compose key, not external name, creates them before startup and keeps them after the project ends.

#### `jobs.bind-sources`

Started services cannot bind-mount the job tree. Before creating volumes or containers the runner checks interpolated or expanded sources in the resolved config, refusing failed resolution but allowing external host paths such as sockets.

#### `jobs.outputs`

At the end of the job the runner copies declared outputs from the container's working directory, replacing any interrupted directory copy.

#### `jobs.tmpfs-size`

Each service tmpfs mount needs a positive literal size: bytes or `k`, `m`, `g` for `size=`, or `tmpfs.size` for a long-form `type: tmpfs` volume mount. wrq refuses interpolation, percentages and named volumes with `driver_opts: type: tmpfs`.

For throwaway data, use a service mount such as `tmpfs: ['/var/lib/postgresql/data:size=1g']`. Use the image's exact data path to replace its anonymous volume. wrq leaves the mount and Compose command unchanged.

## Compose environment

#### `jobs.env-validation`

A job's `env` must map names matching `[A-Za-z_][A-Za-z0-9_]*` to strings. wrq rejects `WRQ_*`, `DOCKER_*`, `HOME` and `PATH`, including on recovered attempts, so jobs cannot redirect Compose. `env_file` is not supported in the job declaration.

#### `jobs.env-scope`

Declared values such as `env = { NAME = "value" }` override runner and project `.env` values only for that job's Compose calls, including volume resolution. wrq supplies `WRQ_JOB_ID`, substitutes only `${WRQ_JOB_ID}` in declared strings and saves resolved values for recovery.

#### `jobs.env-redaction`

Compose and volume diagnostics and attempt debug output identify variables without printing their values.

#### `jobs.env-privacy`

Public job records omit the raw declaration; internal durable records retain it. Submission and job debug output contain identifying metadata only.

Compose files still choose which variables enter their containers, and the generated override still enforces CPUs and memory.

## Monitoring and retention

- **States and controls.** Queued, Running, Stopping, Ended. Cancel and re-prioritise a queued job. No hold for container jobs; wrq itself may freeze a freeze-ready job on overload (see [overload freeze](../operating/scheduling.md#pool-load-brake-and-overload-freeze)), never on request.
- **Display.** State and elapsed time, host and pinned CPUs (or its pool), live and peak CPU and memory against the limits, throttled and frozen time, time since the last output, and steps parsed from the output using the step marker format: `[step <depth> <name>: started]`, then `passed in <N>s` or `failed (exit <N>) in <N>s`.
- **Retention.** A capped log keeps its head and tail with a marker. In the combined service, `[retention].attempts` sets the minimum age for pruning a manager-confirmed attempt of an ended job. `[retention].archives` sets the minimum age for pruning unreferenced inputs. Both default to 72 hours. The disk floor guards admission and does not shorten these windows.

#### `jobs.engine-logs`

With the host log mount, the runner keeps one bounded engine log per service on tmpfs and removes it at teardown or orphan cleanup. The retained attempt log stays separate.

## Shared tools volume

#### `jobs.tools-volume`

With `tools = true`, the runner mounts the persistent host volume `wrq-tools` at `/opt/wrq/tools` on every started service. The volume survives job cleanup.

CI runners configured for shared tools use the same volume. Select a [project namespace](../operating/tools-volume-isolation.md) with `WRQ_TOOLS_PROJECT` to separate mise state and Rust homes under `/opt/wrq/tools/projects/<project>`.

#### `jobs.tools-lock`

The installer serialises installs and verification with a separate `flock` per namespace. It bounds lock waits and install attempts and restores previous Rust entries before releasing the lock on timeout, so concurrent jobs cannot use a partial installation.
