# Manager HTTP API

The manager serves the Web UI and `/api/v1` on `WRQ_HTTP_ADDR` (default
`0.0.0.0:8080`). Restrict access to trusted clients or configure `[auth]`.
The [API viewer](../api/) lists request and response types. The
[MCP server](../using/mcp.md) uses a separate `/mcp` endpoint.

## Job list reads

Filter `GET /api/v1/jobs` by `project`, `worktree`, `kind` and `outcome`.
For each subsequent page, pass `X-Wrq-Next-Before` as `before` and keep the
same filters. `?all=1` requests the full list in one response, as MCP status
does. Prefer bounded reads.

#### `api.job-order`

The default list returns active jobs first, then the newest 100 ended jobs. Following the cursors for an unchanged snapshot returns each matching job once. The last page omits the continuation header.

#### `api.page-limit`

A bounded page contains at most 200 rows and fewer than 200,000 encoded bytes. The continuation cursor identifies the last row returned, even when the byte limit cuts the page short.

#### `api.page-input`

A nonpositive or malformed `limit` or an unknown `before` cursor returns 400. A valid cursor at the end returns an empty array.

#### `api.row-truncation`

List rows limit display strings to 512 UTF-8 bytes and maps and arrays to 64 entries. Shortened rows carry `truncated: true` and preserve ID, state and times. `GET /api/v1/jobs/{id}` retains the full detail.

#### `api.snapshot-age`

Jobs and hosts identify their published snapshot with `X-Wrq-Snapshot`. Bounded job pages also return its age in milliseconds in `X-Wrq-Snapshot-Age-Ms`.

When the queue is idle, the manager can refresh the host readings without
rebuilding unchanged job rows or waking clients waiting for a job to change
phase. The snapshot age describes the refresh, not the age of an individual
CPU reading.

The client list and socket `ls` return optional `snapshot_age_ms`. `wrq ls`
writes the age on stderr, leaving the JSON array unchanged.

#### `api.ended-page`

`GET /api/v1/history` returns `{total, jobs}` in reverse end-time order. The list filters plus `from` and `to` select matches. `offset` and `limit` slice the result without changing the filtered `total`.

#### `client.list-cursor`

`wrq ls --all-pages` follows the continuation cursor and refuses a repeated cursor rather than looping.

#### `client.snapshot-age`

When `wrq ls --all --json` warns that a queue snapshot is old, it writes the age in whole seconds to stderr. Only the job list goes to stdout.

## Submitting a job

Send `POST /api/v1/client/submit` as `multipart/form-data`. Include `archive`
(the gzip-compressed job tree, `application/gzip`) and `job_file` (job file
text). The compressed archive cap defaults to 64 MiB. The manager sets it
with `--archive-cap` and the CLI uses `WRQ_ARCHIVE_CAP`, both in bytes.

#### `api.submit-body`

The manager rejects unsupported media and corrupt archives. A job file over 65,536 bytes or a request over 65 MiB including multipart framing returns 413, independently of the archive cap.

#### `api.submit-query`

Submission requires `id`, `project`, `worktree` and `name`. Query values are limited to 1,024 UTF-8 bytes each, with up to 32 arguments and 4,096 bytes for the encoded query. Invalid `X-Wrq-Rerun-On-Loss` booleans return 400.

Optional fields include `agent`, `branch`, `repository`, `owner` and repeated
`args`. Use `X-Wrq-Rerun-On-Loss` for the job’s fenced rerun choice.

#### `api.submit-retry`

Retrying a submission with the same ID follows the existing job rather than creating a second job.

#### `api.submit-model`

A model submission supplies `kind` (`tla` or `quint`), `configuration` and checker `identity` together. The kind must match the job file. `size` is optional. Container submissions omit model metadata.

#### `api.critical`

The manager checks authorization for `X-Wrq-Critical: true` when the job arrives.

## Foreground leases and wait

#### `api.lease-window`

Send the foreground lease secret in `X-Wrq-Lease`, never in a URL. At submit,
`X-Wrq-Lease-Window` can request a minimum duration such as `1320500ms`, up to
one hour. It requires a lease. The manager uses the larger of that window and
its configured grace at submission, renewal and restart.

#### `api.lease-renewal`

`POST /api/v1/client/lease?id=ID&worktree=PATH` renews the lease. The worktree
is optional and checked when present. Success returns `{renewed: true}`. A
missing or mismatched lease or a refused worktree returns 400.

#### `api.wait`

`GET /api/v1/client/wait?id=ID` returns `ended`, `outcome` and `exit_code`
when the job ends or pauses. After at most 250 ms it can return `ended: false`;
repeat to keep waiting. Neither wait nor replay renews a lease.

## Replaying output

Start with `GET /api/v1/client/replay?id=ID&seq=0&offset=0`. On each subsequent
request, send the previous response’s top-level `attempt` along with `next.seq`
and `next.offset` as `?id=ID&attempt=ATTEMPT&seq=SEQ&offset=OFFSET`. `seq` is
the durable record sequence and `offset` counts bytes within that record,
including its final newline.

#### `api.replay-cursor`

Each response carries at most 128 KiB of text on UTF-8 boundaries with its stream and service. Following `next` reconstructs retained output without repeats. `gap: true` signals missing output.

#### `api.replay-attempt`

A cursor for the current attempt continues at its saved position. When `attempt_changed` is true, the server has already restarted replay at the new attempt’s first line. Treat this response’s text as the start of the new attempt and continue with its `attempt` and `next`.

#### `api.replay-completion`

`phase` can already be `ended` while output remains. The final result is available once `more` is false and `ended` is true. An empty live response does not imply completion.

#### `api.replay-pressure`

At the live end, replay waits up to one second for new output. Its separate limit of 256 concurrent requests keeps ordinary reads available under load. Retry a 503 from the last acknowledged cursor.

## Job details and controls

#### `api.job-detail`

`GET /api/v1/jobs/{id}` includes the source, assigned host, CPU IDs, memory,
steps, attempts and resource samples. `submitted_at` and `ended_at` are UTC
timestamps. A queued pool job has no host until placement. `container_count`
counts containers attributed to the job at the last usage sample. A `log_error`
does not hide job metadata.

#### `api.step-links`

A step’s zero-based `line` points to its retained start marker. If retention removed that marker, `line` is null.

#### `api.model-size`

Model records include the specification, selected size, content ID, checker
thread count and, for TLC, the thread count needed to resume. A queued model
shows the size it would get now. An admitted one keeps its original limits.

#### `api.model-expectation`

`expected` describes an expected violation that occurred; `unexpected` means
the result disagreed with the expectation.

#### `api.model-comparison`

`GET /api/v1/jobs/{id}/comparison` compares a running check with earlier runs of the same configuration.

#### `api.ci-source`

CI records identify the forge, project, commit, run, ref and run URL when
available. Lookup is asynchronous. A temporary `repo-<id>` name or missing run
number need not indicate a failed submission.

Use the following paths relative to `/api/v1/jobs/{id}`. See
[Who can control jobs](../using/job-control-ownership.md) for ownership and
state restrictions. A container job accepts only cancel and priority.

| Request | Effect |
| --- | --- |
| `POST /cancel` | Cancel the job. Repeating cancellation is safe. |
| `PATCH /priority` | Set a queued job's signed 32-bit `priority`. |
| `POST /pause` | Request a checkpoint and pause a running model check. |
| `POST /resume` | Queue a retained checkpoint first. Optional overrides: `size`, `timeout_secs`, `memory_mib`. |
| `POST /freeze` | Release CPUs but keep memory. The timeout keeps running. |
| `POST /unfreeze` | Wait for the same CPUs, then continue. |
| `POST /hold` | Hold a queued model check with an optional `reason`. |
| `POST /release` | Make the held job eligible again. |

## Service state

#### `api.service-state`

`GET /api/v1/status` reports recovery while the manager reconciles jobs on startup, alongside queue hold, version and usage. `GET /api/v1/queue` includes the hold and drain report. Frozen jobs do not appear in the drain report.

`POST /api/v1/queue/hold` accepts an optional `reason`. Use
`POST /api/v1/queue/release` to clear the [queue hold](../using/job-control-ownership.md#control-refusal-inventory).

#### `api.pool-state`

`GET /api/v1/hosts` and `GET /api/v1/ledger` show host availability, CPU ownership, borrowing, capacity and waiting jobs. `GET /api/v1/config` includes history disk usage and each host’s configuration, platform and job kinds.

## Stats and measurements

#### `api.stats-filter`

`GET /api/v1/stats` accepts `project`, `kind`, `outcome` and `window` (`1h`, `24h`, `7d` or `all`). Omitting `project` selects all projects; `project=` selects the empty name.

#### `api.stats-choices`

`choices` lists projects and kinds independently of filters, up to 500 each. Names over 128 UTF-8 bytes are omitted. `truncated` indicates omissions.

#### `api.stats-groups`

`names` and `sizes` group ended jobs. `overview` groups containers by project and job name, and model checks by project and kind. Model rows have null names and memory figures. `latest_job` is the last job to end in the filtered group.

Compare declared and peak memory, CPUs, running and waiting times (median,
p95 and maximum), outcomes and unused GiB-hours. `at_cap` distinguishes a cap
stop from an ordinary pause. CI project names use the repository name plus
` ci`, for example `?project=demo+ci`.

#### `api.stats-totals`

`totals` covers the window regardless of job filters. `used_gib_h` comes from the ledger. Sampled CPU-hours and `metrics.sampled_memory_gib_h` use the metric store, independently of ledger retention.

#### `api.sample-coverage`

`metrics` is null if the metric store is unavailable. `samples_since` and
`allocations_since` are the oldest retained UTC timestamps or null.
`sample_hosts` and `pool_totals` report the first included sample or overlapping
rollup minute. Untagged samples appear only in host totals. A missing host
or empty pool list means no samples, not zero use.

#### `api.allocation-counters`

`allocations` groups gauges by host and scope. CPU use is in thousandths,
memory use in bytes and declared memory in MiB. Gauges report mean and maximum
or null when unavailable. Reclaim, freeze and frozen-time counters report the
difference across the window or the last value after a reset. Throttled time
is null if a counter, baseline or attribution is missing, including for
rollups without counters. A zero first counter establishes a baseline.

## Model run history

#### `api.run-history`

`GET /api/v1/history/runs` requires `project`, `job` and `configuration`.
Filter by `outcome`, `complete`, `engine` or `comparable`. The response
includes the reference hashes and runs newest first. A comparable run matches
all supplied `spec` and `config` hashes. Omit both to compare with the newest
run. Fetch one series with `GET /api/v1/history/runs/{id}/series`; 404 means
the run is unknown or its series has expired.

## Log windows, search and tail

Use these paths relative to `/api/v1/jobs/{id}`:

| Request | Result |
| --- | --- |
| `GET /log?from=N&count=M` | Retained records, starting at index N. Default 100, maximum 2,000. |
| `GET /attempts/{n}/log` | A window for one attempt. Both window routes accept `stream` and `service`. |
| `GET /log/search?q=TEXT&limit=200` | Case-insensitive literal search. Exact total, at most 1,000 returned indexes. An empty query matches nothing. |
| `GET /log/raw` | Merged text. Select `?stream=stdout` or `?stream=stderr` to omit markers and other streams. |
| `GET /tail?from=N` | Server-sent batches of up to 2,000 records. Without a starting point, follow from the current end. |

#### `api.log-window`

Each window returns parallel `lines`, `streams`, `sequences` and `newlines` arrays. Filters apply before indexing. A retained index counts from zero and includes omission markers; it is not a durable sequence.

#### `api.log-search`

Search returns the exact match count even when the list of retained line indexes reaches the requested limit.

#### `api.log-raw`

Raw downloads preserve newline termination across chunk boundaries. A stream filter excludes other streams and omission markers.

#### `api.log-tail`

A tail without a cursor starts at the current end. `?after=SEQUENCE` takes precedence over `from`. If retention removed output since that sequence, the tail signals a reset and the omission.

#### `api.attempt-log`

An earlier attempt has its own window, separate from the current log. Search and raw download requests for earlier attempts return 405.

#### `api.log-expiry`

Expired logs return 410 without hiding job details. Earlier attempts report the retention age when known. A missing attempt returns 404, not 410.

#### `api.log-availability`

When an earlier attempt’s host is unreachable, the manager marks a cached copy with its last confirmation time or returns 503 if no copy is available.

## Client download

#### `api.download-identity`

`GET /download/wrq` serves the Linux binary and `GET /download/wrq.sha256`
serves its checksum. Both carry `X-Wrq-Version`. Read `X-Wrq-Client-Identity`
from the checksum response and request `/download/wrq?identity=VALUE`.
If the binary changes while the manager computes the checksum, it reopens the
current binary and tries once more. A second change or a download that no
longer matches the requested identity returns 412. A missing binary returns 404.

#### `client.update-checksum`

`wrq self-update` retries the pair once if either request returns 412. It refuses mismatched bytes without replacing the installed client.

## Errors

JSON errors include `error`. Common responses are 400 for invalid input,
404 for unknown jobs or routes, 405 for a wrong method, 409 for a disallowed
control or state, 410 for expired logs, 413 for an oversized body, 500 for a
storage fault and 503 for overload.
