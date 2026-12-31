# CLI commands and ownership

| Command | Behavior |
|---|---|
| `wrq run <job>` | Submits a container job and follows its stdout/stderr in the foreground; interrupting cancels the job |
| `wrq submit <job>` | Enqueues a container, TLA+, or Quint job and prints its job id (plus `source_archive_receipt` with `--json`) |
| `wrq wait <id>` | Follows a live job (or replays with `--replay`) and returns its exit code; interrupting **never** cancels the job |
| `wrq status [id]` / `wrq ls` | Inspects queue position, memory/CPU blockers, expected start, and ended jobs (`--all` across worktrees, `--json` for scripts) |
| `wrq cancel <id>` | Cancels a queued or running job in the owning worktree (or cross-worktree with `--manager-credential`) |
| `wrq tla resume <id>` | Puts a paused or OOM TLA+/Quint job first in the queue and recovers its checkpoint (`--size`, `--timeout`, `--memory`) |
| `wrq hosts` | Shows pool hosts, CPU sets, pool load, disk/memory headroom, image hygiene, and live peer queues |

See [Who can control jobs](job-control-ownership.md) for worktree checks and the commands that accept a Manager credential.

- **Source and scope.** The client takes the project from the Git repository name, the worktree from its root, and the optional agent from `WRQ_AGENT`. It records the unauthenticated [job owner label](../reference/glossary.md#jobs-inputs--lifecycle) from the client config. `status` and `ls` default to the current worktree. There is no `fetch` command.
- **Job declarations.** The client looks for `.wrq.toml` from the current directory up to the Git root. `-f <file>` selects a different declaration; arguments after `--` are appended to the job's command.
- **Foreground output.** A completed job's `wait` returns its outcome without reading the log unless you use `--replay`. On multi-service jobs, `run` and `wait` show the main service; `--sidecars` adds the rest. The job's stdout and stderr stay on their respective streams. While queued, the client writes a `wrq:` position and blocker line at the start and every 10 seconds by default. While running, it prints new output until the final line.
- **Model jobs.** Submit and wait separately. By default host configuration refuses `run` for TLA+ and Quint. When `wait` returns `75` at the time cap, the owner can run the printed resume command and wait again.

#### `client.submit-receipt`

When submission specifies an expected source digest, the client checks the archive receipt against it and reports a mismatch.

#### `client.model-submission`

The default host policy rejects foreground model checks. Submit a TLA+ or Quint job first, then wait for its result.

#### `client.output-streams`

Replay preserves stdout and stderr separately. It includes only the main service by default and includes the other services with `--sidecars`.

## Outcomes and exit codes

#### `client.exit-status`

`wrq run` and `wrq wait` return the job’s outcome as an exit code, preserving a failed command’s own code. `wrq submit` reports submission, not the eventual result.

| Outcome | CLI exit code | Meaning |
|---|---|---|
| `passed` | `0` | The main container or model check succeeded. |
| `failed` | Job’s exit code | The job exited with a nonzero code. |
| `paused` | `75` | A model check paused by request, at a time or disk cap, after interruption or after a failed resume. Check the [resume instructions](model-checking.md). |
| `timeout` | `124` | A container job exceeded its time cap and was stopped or killed. |
| `cancelled` | `130` | The owner cancelled the job or its foreground lease expired. |
| `oom` | `137` | The job hit its memory limit (Docker `OOMKilled` or kernel cgroup `oom_kill`). |
| `error` | `70` | The host, runner or `wrq` encountered a fault. |

The CLI also returns `64` for usage errors and `69` for connection failures.
Check stderr for the reason. For example, an out-of-memory message tells you
which limit to raise:

```text
wrq: job 4f2a oom: killed at its 8g memory limit; resubmit with a higher limit
```

## Connection and fallback

#### `client.context`

Docker context selection takes the first available value in this order: `--context`, `WRQ_CONTEXT`, the setting saved by `wrq config set context <name>`, then `default`.

#### `client.transport`

`wait` uses the configured `/api/v1/` URL. If no URL is set or the initial connection cannot open, the client can use `docker --context <host> exec -i wrq-runner wrq vm <verb>`. A refusal is not a connection failure.

`wrq hosts` and model submissions require HTTP. Optional `[auth]` protects the HTTP API; Docker contexts use SSH. Each exec command carries a protocol version. The time formats require the manager, runners and exec clients to speak the same version; a mismatch names the side to update.

#### `client.exec-deadline`

After a Docker exec deadline, the client reports the timeout and may retry a supported read once over configured HTTP. It does not replay a mutation.

## Foreground lease and reconnect

#### `client.foreground-lease`

`wrq run` renews its foreground lease while the job is live and stops renewing when the job ends.

#### `client.run-interrupt`

Interrupting `wrq run` requests cancellation of its own job over HTTP or exec.

#### `client.wait-interrupt`

Interrupting plain `wrq wait` stops observation with exit code 130 and leaves the job running.

#### `client.reconnect`

After a connection loss the client retries within the reconnect window (10 minutes by default). It resumes at the last acknowledged replay cursor and reports any gap in retained output.

#### `jobs.lease-expiry`

The manager cancels an abandoned foreground job after the lease expires and records the reason.
