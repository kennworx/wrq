# wrq-cli

The `wrq` binary: the agents' commands (`run`, `submit`, `wait`, `status`, `ls`, `cancel`, `tla...`,
`queue...`) and the container entry points of the coordinator and the runner. See `DESIGN.md`,
section 6, for the client.

## Updating the macOS client

When the runner's protocol or version changes, update your checkout to the runner's revision
and run `just install` from the repository root. It runs
`cargo install --path crates/wrq-cli --locked --force` with the checkout's Git commit as the build ID.
The plain Cargo command still works, but without a build ID `wrq version` reports an unknown build.

`wrq self-update` cannot update macOS: the runner serves a Linux x86-64 binary. Compare the Git
commit and protocol shown by `wrq version` with `wrq version --runner --long` to spot a stale client.

## Selecting TLA configurations

`wrq submit tla/replication --config tla/replication/Lease_nomargin.cfg` submits only that
configuration of the declared TLA job. `--config` is repeatable on `submit` and `run`: use a
declared configuration name or a repository-relative path, optionally prefixed with `./`, or an
absolute path inside the worktree. Repeated selections are submitted once, in first-mentioned
order; without the flag all configurations are submitted. The flag is TLA-only. Unknown or
ambiguous selections fail before any request, with the declared choices and exit 2. Selected
configurations use the same content id, cache entry and history key as a whole-model submission.

`wrq submit --json` prints one JSON array in submission order. Each record has `configuration`
(the declared name), `path` (the configuration path as written in the job file), and `id` (the
job id: a content id for TLA and Quint, unique per submission for container jobs). For container
and Quint jobs, `configuration` and `path` are null. For example:

```json
[{"configuration":"Lease_nomargin.cfg","path":"Lease_nomargin.cfg","id":"<content id>"}]
```

`wrq run --json` is refused with exit 2 because run streams job output on stdout; use
`submit --json` followed by `wait` instead. If a later submission fails, stdout holds the array of
accepted records, stderr reports the failure, and the command exits nonzero. Without `--json`,
submit's output is unchanged.

## Job owner label

Set `wrq config set owner NAME` to record a name on new submissions. Otherwise wrq uses the
client host's login name (`USER`, then `LOGNAME`), or the account reported by `id -un` if
neither is set. `wrq status` and the job page show the recorded job owner even if a model job
is shared across worktrees. Docker shows it on job containers as `wrq.source.owner`. This is an
unauthenticated label: nothing on the local network proves it, and it grants no permissions.
In mgr-to-mgr RPC, the authenticated identity is the peer's key, not this label.

`wrq wait ID` returns the verdict of an already ended job without reading its log. For a live job,
it still follows output from the beginning. Use `wrq wait ID --replay` to read retained output after
completion, and add `--sidecars` to include sidecar output. `wrq run` still streams output even if
the job ends before the client starts following it.

## Client transport

Set the runner's HTTP address once per machine:

```sh
wrq config set url https://wrq.pve.local
```

Version, status, ls, queue status, capabilities, runs and series read through that address.
`wrq client hosts` is HTTP-only, with no exec verb, by design; it also accepts `WRQ_URL`.
The topology spec's possible later exec access is unscheduled.
Container, TLA and Quint submit, wait, foreground lease renewal, cancel, priority, pause, resume, freeze, unfreeze,
hold, release, queue hold, queue release and reload also use HTTP. Submission uses the
generated multipart client, buffering the request in memory; it refuses a body over 65 MiB before
sending with `submission exceeds 65 MiB body limit`. HTTP submit accepts at most 32 arguments; each
argument and each of id, project, worktree, agent, branch, owner, job name, model configuration and identity is limited to 1024 UTF-8
bytes, and the encoded query to 4096 bytes. The client names an exceeded limit before sending. The
generated client limits the response to 16 MiB. No client verb uses exec as its primary transport;
`wrq client hosts` has no exec fallback. Without `url`, or if the first HTTP connection cannot open,
the other HTTP-capable calls use Docker exec. See the
[control transport measurement](../../docs/http-control-measurement.md) for fixture timings and
their limits. Once a connection opens, transport faults and transient gateway failures are retried over
HTTP; a refusal is returned without retry. If a Docker exec call reaches its deadline, the client
reports it without waiting out the reconnect window. It tries a supported read once more over
configured HTTP, but does not replay writes or switch the transport of an exec log stream. A
foreground wait that reaches this deadline leaves its Job to the normal lease expiry instead of
sending a cancellation. `WRQ_CALL_SECS` overrides the ordinary 10 s per-call deadline;
for Docker exec, the local process group gets TERM at the deadline and KILL one second
later if it has not stopped. Long operations have separate defaults: submissions allow
at least 630 s for intake and reply. Checksum-bearing runner version queries, status,
history, unpaged exec lists, exec wait, checkpoint validation on resume, reload, bulk
cancellation, runner update actions and image operations that inspect or change the engine
normally keep their 30 s allowance. Image cleanup preview
has a separate 605 s limit; apply observes the runner's individually bounded engine calls.
`wrq self-update` allows 120 s per HTTP download request; its Docker binary transfer is
outside the coordinator call limit. HTTP replay and foreground lease renewals use short
requests, not one call that waits for the job to finish.
`WRQ_RECONNECT_SECS` (default 600) sets the reconnect window and
`WRQ_POLL_MS` (default 500) sets its retry interval, except when following HTTP replay for `run`
or `wait`: replay retries back off from 1 s, doubling to a maximum of 10 s, independently of
`WRQ_POLL_MS`. `WRQ_CONTEXT` and `WRQ_RUNNER_CONTAINER` override
the Docker context and runner used by exec; `--context` takes precedence. The read URL is set in
the client config, not by `WRQ_URL` (which is used by MCP and self-update).

For diagnosis, `WRQ_TIMING=1` prints one line per generated HTTP request on stderr: method,
path without query, total time through reading the response body, and the server's `Server-Timing`
value when supplied. For `run` and `wait`, a final line reports `calls=` (including lease renewals
and reads), `longest_ms=` (the longest HTTP call), and `job_ms=` (the job record's elapsed time
from submission to end). When one command follows multiple jobs, `jobs=` gives their count and
`job_ms` sums their recorded durations. `job_ms=unavailable` means a duration is missing or
invalid; this can occur on an error, interruption or old record. It does not change the transport
or TLS configuration.

`wrq ls --all` reads one bounded page: 50 jobs by default, active jobs first and then ended
jobs newest first. `--limit N` selects a positive page size, capped at 200 with a notice; `--before ID` continues after the
specified job. When more remain, the last line says `more:` followed by the next command, including
the selected filters; with `--json` it goes to stderr so stdout remains valid JSON. `--all-pages`
follows every continuation and prints one combined listing. Exec lists use the coordinator's
unpaged ordering, which can differ from HTTP's active-first/newest-first order. Status reports when
its bounded view omits jobs.
JSON on stdout is an array of listing summaries, not full job records: series, per-container
resource details and other detail fields are omitted; `attempt.last_output_ms` remains. Use `status
--json` for full records. Explicit paging requires HTTP and is refused if unavailable,
rather than silently returning an unpaged socket reply. The list can change between pages.

## Job ownership

`status`, `ls --all`, `queue status`, logs and waits without a lease remain open reads. The
coordinator refuses `cancel`, `priority`, `tla pause`, `tla resume` and lease-bearing waits on
another worktree's job with `job <id> belongs to worktree <worktree>` (exit 64). Queue hold,
queue release and reload are for the owner or Manager by operator rule.

This checks the worktree the client claims, not an authenticated identity. A caller can name
another worktree. When the coordinator configures `manager_credential_file`, an omitted
worktree no longer bypasses cancel, pause or resume; without it the legacy unscoped behavior
remains. Queue-level controls have no credential check. See [job control ownership](../../docs/job-control-ownership.md)
for the Manager override, limits, other controls and refusal inventory.

## `wrq mcp`: a read-only MCP server

`wrq mcp` speaks the [Model Context Protocol](https://modelcontextprotocol.io) over stdio, for
manager and planning agents that look at the queue and the hosts without scraping `docker exec`
output or `tmp/ci-*.log`. It only reads. Agents that run jobs keep using the CLI, which streams,
keeps the exit-code contract and prints queued `wrq:` lines every 10 seconds; no tool here runs, submits,
waits for, cancels or re-prioritises a job, or holds the queue. A write tool needs the owner's word,
because wrq cannot enforce against bypassing the queue.

It is a client of the coordinator's [HTTP API](../wrq-coordinator/API.md), `GET` only, at the address
in `WRQ_URL` (the one the page is served on, such as `https://wrq.pve.local`, or `http://pve:8080` on the
coordinator's own port). It needs no token and opens no port. Without `WRQ_URL`, or with an address that
is not http or https, it exits 64 and says so on stderr.

Add it to a Claude Code session:

```sh
claude mcp add wrq --env WRQ_URL=https://wrq.pve.local -- wrq mcp
```

or in `.mcp.json`:

```json
{ "mcpServers": { "wrq": { "command": "wrq", "args": ["mcp"], "env": { "WRQ_URL": "https://wrq.pve.local" } } } }
```

### Tools

Every tool is marked read-only, takes only the arguments below (any other is refused by name) and
answers structured JSON, with the same JSON as text. A bad argument or a fault of the coordinator is a
result marked `isError` that says why.

| Tool | Arguments | Answers |
| --- | --- | --- |
| `wrq_status` | `project`, `worktree`, `kind` (`container`, `tla`, `quint`), `ended` (0 to 50, default 0) | `{queue_hold, recovering, jobs, ended?}`: the live jobs (queued, held, running, frozen, stopping, paused) with `id`, `name`, `kind`, `state`, `priority`, `size`, `host`, `cpu_ids`, `mem_gib`, `project`, `branch`, `elapsed_s` (running) or `queued_s_ago`, `position`, `last_output_s_ago` (running) and `waiting_for` (`[{host, reason}]`, queued); `ended` lists that many of the latest ended jobs |
| `wrq_hosts` | none | `{hosts}`: per host `state` (`up`, `silent`, `down`), `free_cpus`, `lent` (`[{cpu, job}]`), `usable_memory_mib`, `used_memory_mib`, `free_memory_mib`, `running` admissions, `waiting`, `disk_short`, and in a pool `platform`, `kinds`, `load` |
| `wrq_job` | `id` | One job: the list fields, `exit_code`, `outcome`, `peak_mem_gib`, `steps`, `usage` (the latest CPU and memory sample), `waiting_for` while queued, and for a TLA or Quint check `tla`: `progress`, `estimate_note`, `probe`, `cap_s` and the latest 20 `levels` of `levels_total` (`levels_columns` names them) |
| `wrq_log` | `id`, `from` (default 0), `count` (1 to 200, default 100), `stream` (`stdout`, `stderr`), `service` | `{id, from, total, next, lines, streams, services?, ended}`: the retained records from an index, a line cut at 2000 characters; `next` is where to continue, null at the end. A stderr line is not necessarily an error |
| `wrq_history` | `project`, `job`, `configuration` (all required), `outcome`, `complete`, `engine`, `comparable`, `limit` (1 to 50, default 10) | `{key, reference, total, runs}`: the earlier runs of one TLA or Quint configuration, newest first (`total` counts all that match, `runs` the first `limit`), each with `run`, `engine`, `identity`, `size`, `host`, `started_ms`, `ended_ms`, `outcome`, `complete`, `running_ms`, `paused_ms`, `counts`, `peak_memory` and `peak_disk` (bytes) and `comparable`: whether its spec and configuration equal the `reference` (the newest run's). No level series |

The estimate of a running TLA job from earlier runs is in `wrq_job`'s `tla.estimate_note`;
`wrq_history` does not repeat it.

### Tests

`src/mcp_tests.rs` drives the protocol against a fake API, `src/mcp_tools_tests.rs` checks each tool's
result shape and that there is no write tool, and `tests/mcp.rs` runs the built `wrq mcp` over stdio with
a scripted MCP client against a fake coordinator on HTTP. None of them touches Docker.
