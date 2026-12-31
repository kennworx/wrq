# wrq API contract

`main.tsp` defines the page reads and the client operations below. `just api` regenerates the
Rust types, server traits, client and OpenAPI document; `just ci gate` checks that they are fresh.
This table describes the **contract**, not whether an HTTP handler or client transport is deployed.
The `/api/v1/client/` operations use the exec response envelope, distinct from the page's display
records under `/api/v1/`. Attempt end rows carry `started_at` and `ended_at` as Unix
milliseconds and `waited_s` as seconds until the next attempt started. These fields are null
when their timestamps are unknown, including on older rows; the final row has no wait yet.

## Runner verbs

`runner/main.tsp` separately describes the coordinator-to-runner exec JSON envelopes and
verbs. `just api` generates the HTTP client and irpc protocol for the same runner `Api`.
The generated HTTP client also accepts `wrq_manager::RunnerExec` as its transport: it
uses the existing Docker-context exec call, not a network listener. The coordinator keeps
its current dispatch. Embedded domain records marked `unknown` retain their Rust serde shape.

The start variants and the image checks can carry a base64 gzip job tree. The generated
irpc limit is **16 MiB for the entire message**, including base64 and framing overhead.
Before enabling irpc for these verbs, transfer archives that might exceed it via a chunked
or blob route and reference the verified archive by content identity. The exec limit
and archive handling are unchanged.

## Draft peer contract

[`contracts/peer`](../../contracts/peer/main.tsp) separately defines the draft mgr-to-mgr
messages. `just api` generates its types, client and irpc protocol, not a server. See the
[draft peer rules](../../mdbook/reference/peer-contract.md) for ALPN, archive transfer and placement leases.

## Client verbs

| Exec verb / client use | Contract status |
| --- | --- |
| `version` (`wrq version --runner`, `wrq status --runner`, install) | In contract: `GET /api/v1/client/version`. Optional `runner_cpu` holds the Linux process total and sampled CPU by thread name, excluding child processes. Missing minute baselines are null. Optional `http_route_costs` lists process-lifetime handler costs by route template and status class, highest total CPU first. |
| `versions` (`wrq version --runner --all`) | In contract: `GET /api/v1/client/versions`; lists the volume versions. |
| `status` | In contract: `GET /api/v1/client/status`. Optional `id` selects one job within the worktree scope before any response limit. Attempt level series keep at most the 32 newest records and 32 KiB encoded per job; `truncated: true` signals omitted records. The job page shows their progress. A response stays below 900,000 encoded bytes by omitting oldest ended jobs first, then live jobs; `omitted` counts them and `next` names the last retained job for `wrq ls --before`. Without a worktree, phase counts include all jobs and the list keeps at most 100 ended jobs. |
| `ls` | In contract: `GET /api/v1/client/ls`; jobs are listing summaries, not the full records returned by status. The summary omits series, per-container resource details and other job details; it keeps the last output time. For jobs with multiple attempts it includes the attempt number, end rows, current attempt times and, when known, the current attempt's output record count (including wholly omitted records) (`attempt_lines`). The count is absent when an older attempt lacks truncation history. A single-job lookup always includes `main_service`: the main service for a job with sidecars, or an empty string otherwise. Older coordinators omit it. `--paused` and `--at-cap` are client-side filters. A page defaults to 50 jobs, active first and then ended newest first. An explicit `limit` is capped at 200; `before` continues after the named job in the same ordering. A page also stops before 900 KiB of encoded jobs, so it can hold fewer jobs than its limit; a single job over that bound is returned alone. A `next` job id is returned when more matching jobs remain. An unknown cursor is refused. |
| `queue-status` | In contract: `GET /api/v1/client/queue-status`. When the head has tmpfs, `head_memory_split` carries its declared `memory_mib` and `tmpfs_mib`. The same optional split is `memory_split` on waiting rows in `/api/v1/hosts` and `/api/v1/ledger`. |
| `cancel`, `priority` | In contract: `POST /api/v1/client/cancel`, `POST /api/v1/client/priority`. |
| `pause`, `resume`, `freeze`, `unfreeze`, `hold`, `release` | In contract: `POST /api/v1/client/<verb>`. |
| `queue-hold`, `queue-release`, `reload` | In contract: `POST /api/v1/client/<verb>`. |
| `submit` (`wrq submit`, first half of `wrq run`) | `POST /api/v1/client/submit`: multipart gzip archive and job file, bounded metadata and an optional lease header. Model jobs add kind, configuration, optional size and checker identity query fields; all three job kinds use HTTP when a URL is configured. See `crates/wrq-manager/API.md`. |
| `wait` (`wrq wait`, second half of `wrq run`), output replay and foreground lease renewal | Replay accepts an optional one-based `attempt` identifying the cursor's attempt. The response carries the current `attempt` and `attempt_changed`; when they differ, the cursor is reset and replay starts at the first record of the current attempt. Omission preserves older clients' behavior; older coordinators omit both response fields. |
| `capabilities` (model submission policy) | In contract: `GET /api/v1/client/capabilities`. |
| `runs` (`wrq tla runs`) | In contract: `GET /api/v1/client/runs`. |
| `series` (`wrq tla series`) | In contract: `GET /api/v1/client/series`. |

Status, list, wait and replay job records can carry `original_selection` from the saved declaration.
Its worktree and name identify the original submission, even if the display fields identify a
scoped reference. It records the selected model or tests and declared checker options, not the raw
job file. The HTTP client list omits it for ended jobs, including those pending backfill.
An older coordinator or an unavailable declaration can omit it; bounded replay replies omit it
when it does not fit, rather than shortening any selection value.

`POST /api/v1/client/submit-from?id=…&worktree=…&size=…` gives a scoped `ResumeFailed` or
ended model check a smaller fresh attempt using its saved inputs. It keeps the content id.

A standalone `wrq wait` without `--replay` opts in on the first request with `Wrq-Verdict-Only: 1`
(HTTP replay) or `verdict_only: true` (Docker exec wait). If the job already ended, the reply carries
its exit code without replaying output records. A retention notice may still be returned; unexpected
log loss remains a fault. The verdict reply carries only the bounded job details needed to explain
its outcome. Older coordinators may ignore the opt-in and replay normally.

`wrq config show` and `set` operate on client settings; `config check` inspects the configured
container via Docker, rather than sending an exec verb. `wrq vm <verb>` names the existing exec
transport, not a separate client operation. No authentication is added for this work.
