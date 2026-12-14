# Coordinator HTTP API

`wrq serve` and `wrq coordinate` also listen on `WRQ_HTTP_ADDR` (default `0.0.0.0:8080`). Publish this port behind
the LAN reverse proxy. It is separate from the local Unix socket and versioned `docker exec`
verbs. Anyone who can reach it can use the controls; confirmations belong in the page.
No page is served by this change. Config is loaded at startup; `wrq reload` (the `reload` verb) or SIGHUP reads it again for the jobs admitted afterwards, and switches to a newer version found in `versions/<version>/wrq` of the state directory (the reply's `switching_to` names it). A version is checked against its `manifest.toml` first and refused with the reason if it fails.

## Client submission

`POST /api/v1/client/submit` takes `multipart/form-data` with `archive` (the gzip-compressed job tree, `application/gzip`) and `job_file` (the job file text). Step 499-2 sends this exact contract. The required query parameters are `id`, `project`, `worktree` and `name`; optional `agent`, `branch` and repeated `args` carry the remaining source and command. A TLA+ or Quint model check adds `kind` (`tla` or `quint`), `configuration` (the selected configuration, or the Quint model path) and `identity` (the advertised checker identity), and optionally `size` (`small`, `medium` or `big`): the three required fields come together or not at all, `kind` must match the job file's kind for `name`, and a model job's job file without them is refused with 400. Container jobs send none of them. The coordinator validates a model submission as it validates the exec one. Each value is at most 1024 UTF-8 bytes, at most 32 arguments, and the encoded query is at most 4096 bytes. The job file part is at most 65536 bytes. The optional foreground lease secret is the `X-Wrq-Lease` header, never a URL parameter; request and slow-read logs record only the path, not headers or query.

The optional boolean `X-Wrq-Rerun-On-Loss` header carries the selected job's opt-in separately from the job-file text. Leave the header out to default to false when the job file does not specify the option. The CLI sends a job file without the option so older receivers can still parse it. An invalid header value returns 400.

The whole multipart request is limited to 68,157,440 bytes (65 MiB: 64 MiB compressed archive plus 1 MiB for the job file and multipart framing). This HTTP limit is independent of `serve --archive-cap`: the host's default compressed archive cap is 64 MiB and can be raised, but raising it does not raise the HTTP limit. An oversized request is refused with 413; an unsupported media type with 415. The answer is the exec submit response, including its job id and job record. Retrying the same id and inputs returns the existing job; different inputs are refused. The endpoint has no authentication.

## Client wait and replay

The existing log window includes `ended` but no exit code. Job detail includes an outcome and an
`exit_code` only for a failed job; neither provides a bounded wait and complete exit code together.

`GET /api/v1/client/wait?id=...` returns `{ended, outcome, exit_code}` on an end or pause, or
after at most 0.25 seconds with `ended: false`; repeat the request to keep waiting. It also carries
optional `original_selection`, like status and list. It does not renew a foreground lease.

`POST /api/v1/client/lease?id=...&worktree=...` renews a foreground lease using the same
coordinator `wait` verb as the exec client. The required `X-Wrq-Lease` header carries the lease;
never put it in the URL. `worktree` is optional and, when present, is checked as for exec.
The reply is `{renewed: true}`. A missing or mismatched lease or a refused worktree returns 400.
Foreground submit may send `X-Wrq-Lease-Window-Ms`, a minimum lease window in milliseconds,
including call and poll time. The header requires a foreground lease and is capped at 3,600 seconds.
The coordinator uses the larger of that value and its configured grace at submit, renewal and restart. Plain wait and replay do not renew a lease. This endpoint
has no added authentication.

`GET /api/v1/client/replay?id=...&seq=...&offset=...` returns one record fragment with its
`stream` and `service`, at most 128 KiB of text on UTF-8 character boundaries. Begin at sequence
0, offset 0, and send the returned `next` cursor on the next request. `seq` is the durable record
sequence; `offset` is the byte offset within that record, including its final newline. `gap: true`
means retention omitted output before the returned text. At the end of retained output, `ended`
and `exit_code` report the job's end together; until then, repeat the request. `phase` is
`queued`, `running` or `ended` even when output remains, and `more` says output remains beyond
the returned cursor. Both are optional for compatibility: when an older runner omits them, a
new client treats the phase and remaining output as unknown, and a non-empty chunk as an event;
it immediately requests another chunk after non-empty output, without inferring backlog from its length.
At the end of the log, replay waits for a matching record or a one-second deadline without holding
an ordinary HTTP handler. Replay takes no request body and its 256-slot cap is separate from the
ordinary request cap. At capacity, a dedicated bounded refuser writes 503. If that lane is also full,
WRQ abandons the write to preserve ordinary admission. On persistent HTTP/1.1 this can lose a
response without closing the connection. The existing `WRQ_CALL_SECS` default is 30 s;
must land before this replay cut to lower it to 10 s, the owner's condition for accepting
this limit. If no response arrives, the configured bound ends the wait and the client
can retry within its reconnect window. The Tokio/Axum migration starts with a written plan in
. Replay rate logs count replies and suppressed empty waits per peer, and
abandoned refusals are counted separately in a once-per-minute summary.

## Records and controls

All responses are JSON except raw downloads and tails. Errors have `{error}` with status 400
(invalid input), 404 (unknown route/job), 405 (method), 409 (priority of a nonqueued job, or a
control the job's kind or state does not allow),
410 (expired log), 413 (oversized control body), 500 (storage fault) or 503 (32 active requests).
One additional overload responder sends 503 outside the coordinator loop. While all normal
handlers and that responder are occupied, further HTTP requests remain pending in the listener;
admission, observation, CLI operations and shutdown continue independently of those client writes.

| Request | Response |
| --- | --- |
| `GET /api/v1/jobs` | A bounded array of job summaries, filtered by `project`, `worktree`, `kind`, `outcome`. By default it returns active jobs first and then the newest 100 ended jobs, up to 200 rows and less than 200,000 encoded bytes. `limit` sets a positive row cap (at most 200); continue with `before=<id>` from the `X-Wrq-Next-Before` response header, absent on the last page. The header preserves the array shape. Display strings longer than 512 UTF-8 bytes are cut at a character boundary with `…`, arrays and maps are limited to 64 entries, and a cut row carries `truncated: true`; the id, state and times are never cut and detail remains full. The Ended page instead uses `/api/v1/history`. `?all=1` explicitly requests the unbounded legacy list, retained for MCP status to cover every active job. A record has `exit_code` (the code of a `failed` job, else null) and `expected` (for a TLA or Quint check that passed against an expected violation, the text `<property> is violated` or `a deadlock is reached`, with a Quint property taken from its job file's `must_fail`; else null). |
| `GET /api/v1/jobs/:id` | Job (`series` samples carry `containers`, a map from service or container name to `anon_mib`, `file_mib`, `active_file_mib` and `current_mib`, whole MiB rounded down; absent readings are omitted; older samples have an empty map; `mem_gib` remains the sum of current less inactive file cache). A record's `cap_s` is the size's time cap in seconds for a TLA or Quint job, else null. The detail adds `attempt_number`, `steps`, `series`, `last_output_s_ago`, `peak_mem_gib`, and `oom_reason`: null without a recorded reason; a quota breach names the quota, largest container, each available container's usage and anon/file/current split (or `split unavailable`); a kernel OOM names its last sampled anon/file/current readings, when available; a TLA or Quint job's `tla` panel has `disk_gib`, the engine data the supervisor last measured, and `disk_cap_gib`, the disk cap its size admitted it with (both null without a cap or before a sample), `levels` rows `[running_s, depth, generated, distinct, queue, size, memory_gib, disk_gib]` (`size` the new distinct states of the level, `memory_gib` null before a sample) and `run`, `{id, configuration, spec_hash, config_hash}`, the key of its comparison with earlier runs |
| `GET /api/v1/jobs/:id/comparison` | `{comparison, text}`: a running TLA job against the earlier runs of its configuration, as `wrq status --json` carries it, and the line `wrq status` shows; both null for any other job or before the job has a level |
| `GET /api/v1/hosts` or `/api/v1/ledger` | Array of hosts: `state` (`up`, `silent` or `down`; `up` without a pool), home CPU lists, per-CPU job/borrowing, running admissions, free CPUs/memory (`free_memory_mib` of `usable_memory_mib`), waiting jobs and reasons (`queue held` for every waiting job while the whole queue is held) |
| `GET /api/v1/status` | `{recovering, queue_hold, version, usage}`: how many running jobs the start is still checking against Docker (null once done); the hold of the whole queue, `{since_ms, reason}`, or null; and the running version (the switched-to directory name, else the build's crate version); and `usage`, the line saying what the runner process uses of its own (resident memory, CPU averaged since it began counting), null where `/proc` cannot be read. Answered without the queue snapshot |
| `GET /download/wrq` and `GET /download/wrq.sha256` | The `wrq` client of the version this runner runs, as raw bytes (`application/octet-stream`; the volume's `versions/<v>/wrq`, else the image's `/usr/local/bin/wrq`: a Linux binary), and its checksum as `sha256sum` prints it (`<hex> wrq`). Both carry the version in `X-Wrq-Version`, need no secret and only read; 404 when there is no binary. The checksum response carries `X-Wrq-Client-Identity` (the content SHA-256); a download with `?identity=<value>` returns 412 if its selected file has changed, otherwise serving the same byte snapshot it checked. `wrq self-update` retries the pair once on 412 and verifies the downloaded bytes. The verb `version` also answers `runner_sha256` and `runner_client_path`, the checksum and selected path of that binary |
| `GET /api/v1/history` | `{total, jobs}`: ended jobs with elapsed time and peak memory, newest end first; filters `project`, `worktree`, `kind`, `outcome` (the outcome as the job record names it: `paused` matches every kind of pause, where stats and run history tell `at_cap` from `paused`), `from`, `to`; `limit` and `offset` cut `jobs`, and `total` counts the matches before the cut |
| `GET /api/v1/stats` | `{window, runs, names, overview, sizes, totals, choices, metrics}` (see “Stats overview” below): `metrics` is null when the metric store is unavailable; otherwise `samples_since_ms` and `allocations_since_ms` give the oldest retained timestamps (null when absent), `throttled_seconds` sums the sampled counter deltas, `sample_hosts` gives each host's first included sample (or overlapping rollup's minute start), and `allocations` groups retained records by host and scope within the window, each with its first included timestamp. Declared CPUs, declared memory (MiB), used CPU (thousandths), used memory (bytes), overcommit ratio and host candidate waiting counts have `mean` and `max`; unavailable gauges are null. Reclaims, freezes and frozen microseconds are last minus first, or last after a reset. No allocation records gives an empty list, not zero-valued figures. CPU-hours used come from windowed samples and rollups, independently of ledger retention. `metrics.host_totals` reports sampled CPU-hours, memory GiB-hours and throttled seconds by sample host (including a null host when unknown); a host absent from this array has no samples in the window, not zero use. `metrics.sampled_memory_gib_h` sums sampled memory across hosts and is null when the window has no samples; `totals.used_gib_h` remains the ledger figure. Host and overall `throttled_seconds` are null when a sample lacks a counter, overlapping rollups lack counters, or a nonzero first raw counter has no retained earlier baseline; retained rollups do not carry throttling. A first counter of zero establishes a baseline without earlier history. `metrics.pool_totals` reports the same three figures by host and named pool, with `since_ms` for each pool's first included sample or overlapping rollup minute start. Untagged samples remain in host totals only. An empty array (or an omitted field from an older server) means no pool data. Pool throttled time is null when attribution of the counter delta is incomplete or the total includes retained rollups. `choices` supplies sorted, distinct `projects` and `kinds` for all jobs, independent of filters and window. Each list holds at most 500 values; names over 128 UTF-8 bytes are omitted, and `truncated` is true when any values are omitted. Choices are computed off the loop once per published snapshot. Otherwise: per job name (kind and name, `latest_job` the id of its job that ended last, the largest waste first) and per size, over the ended jobs: runs and outcomes, declared against peak memory (`declared_gib`, `peak_max_gib`, `peak_median_gib`, `peak_p95_gib`, `ratio`), `cpus` and `peak_cpus_max`, `outcomes` counts `paused` (the owner's pause and the system's) and `at_cap` (a stop at the size's time cap) apart, and `outcome=at_cap` filters them, `running_s` and `wait_s` as `{median, p95, max}`, `cap_s` and `waste_gib_h`; `totals` is the host's over the window whatever the filters (`reserved_gib_h` and `used_gib_h`, `unused_share`, `reserved_cpu_h`, `used_cpu_h` and `idle_cpu_h`, `cpus`, `hours`, and the shares of the time a job waited for memory or CPUs, `memory_bound` and `cpu_bound`), over the runs whose use was metered except for sampled `used_cpu_h`; filters `project`, `kind`, `outcome`, and `window` of `1h`, `24h`, `7d` or `all` |
| `GET /api/v1/config` | `{host, loaded_ms, history, config}`: normalized loaded host config, read-only; `history` is `{runs, series, used_bytes, cap_bytes}`, the run history's disk use against its cap |
| `GET /api/v1/history/runs` | `{key, reference, runs}`: the run history of one configuration, newest first; see "Run history" below |
| `GET /api/v1/history/runs/:run/series` | `{run, series}`: that run's level series, read when asked for; 404 when the run is unknown or retention dropped its series |
| `POST /api/v1/jobs/:id/cancel` | Updated job; cancellation is idempotent |
| `PATCH /api/v1/jobs/:id/priority` | JSON body `{priority: <i32>}`; updated queued job |
| `POST /api/v1/jobs/:id/pause` | TLA or Quint job: stop at the next checkpoint (`pause_requested`); the job ends `paused` |
| `POST /api/v1/jobs/:id/resume` | Optional JSON body `{size, timeout_secs, memory_mib}`, the overrides of `wrq tla resume`; updated job, queued first |
| `POST /api/v1/jobs/:id/freeze` | Running TLA or Quint job: `docker pause`; its CPUs are free in the ledger at once, its memory kept; state `frozen` |
| `POST /api/v1/jobs/:id/unfreeze` | Run it again on the same CPU ids; it stays `frozen` until all are free |
| `POST /api/v1/jobs/:id/hold` | Queued TLA or Quint job: optional JSON body `{reason}`; state `held`, with `hold` the reason |
| `POST /api/v1/jobs/:id/release` | Let a held job be admitted again |
| `GET /api/v1/queue` | `{queue_hold, drain}`: the hold of the whole queue, or null, and what a restart waits for: `drain.jobs`, the running jobs (frozen ones are not running) with `id`, `name`, `host`, `running_s`, `cap_s` and `left_s`, the one with the most time left first, and `drain.idle_in_s`, the most any has left (0 when none runs). The cap is a container job's declared timeout or a model check's time cap, and a model check's running time counts its earlier attempts. An untimed build reports `cap_s: 0` and `left_s: 0`; if any running job has `cap_s: 0`, `idle_in_s` has no finite bound and its numeric value is not an estimate. The coordinator verb is `queue-status`, a read: it saves nothing and copies no state, so the page may poll it |
| `POST /api/v1/queue/hold` | Hold the whole queue, every host: optional JSON body `{reason}`; no job starts until released, nothing running is touched; answers `{queue_hold: {since_ms, reason}}` (a queue already held keeps its first hold) |
| `POST /api/v1/queue/release` | Let the queue start jobs again; answers `{queue_hold: null}`, also when it was not held |

The controls above are the coordinator verbs `pause`, `resume`, `freeze`, `unfreeze`, `hold` and
`release` that `wrq tla` sends; a request is the same operation either way. A container job
answers each with 409 and a line saying only cancel and priority apply, as does a control that the
job's state does not allow. Repeating one whose effect is still in place succeeds, and so does an `unfreeze` of a running job that is not
frozen (a retry after it took effect); a control the state no longer allows is refused, for example `pause` once
the job has paused or ended. The coordinator commits the
decision and the ledger change before replying; the pause itself follows within a poll, so a frozen
job's CPUs are free in the ledger for that moment before its containers stop. A frozen job's clocks
keep running, so the timeout of a TLA job counts the time it was frozen.

Pool mode returns every configured host with its own ledger, `platform`, `kinds`,
`available` and `load` (thousandths). Its config response is
`{loaded_ms, volume_margin, history, hosts:[{host, platform, kinds, config}]}`. Queued pool
jobs have `host: null` until placement; container records retain their declared
`platforms`. The combined single-host config response is unchanged.

History time bounds are inclusive Unix milliseconds, against end time (submission time for
older cancelled-before-admission records). Filters match exactly; text query values are URL
encoded. Jobs expose `id`, `name`, `kind`, `state`, `outcome`, `priority`, `source`, `host`, `cpus`
(count), `cpu_ids`, `mem_gib`, `queued_s_ago`, `elapsed_s`, `position`, `lines`, `live`, `note`,
`submitted_ms`, `ended_ms`, `container_count` (the number of containers attributed to the job at its last usage sample, including workflow job and service containers for CI; null before a sample or for older records), `hold` (the reason, or null), `pause_requested` and `stopping_s` (whole seconds a `stopping` job has been
stopping, else null). The UI and `wrq status` say `pausing` only for a TLA or Quint job with a pause requested, and `stopping` for a
container job or a model check being cancelled. A TLA or Quint job's `cpus`,
`mem_gib` and `cap_s` are the values it was admitted with, whatever a reload made of its size since; a
queued one shows its size as it is now, with `memory_note` `if started now`, and a record kept before
admissions were recorded shows the current size, its `memory_note` saying so. States include
`stopping`, `frozen` and `held`. Input archives, declarations, storage
paths and foreground lease secrets are never exposed. A `log_error` does not hide job metadata.
Resource history keeps the latest 120 observed samples, at most one per second, durably. Old
records start with an empty series. Steps carry a zero-based `line` for jumping to their start
(`null` if retention removed it); CPU samples use CPUs and memory samples GiB.
Only the matching start marker's timestamp, depth and exact name can supply that line. Step
events are paired in timestamp order, with starts before completions at equal timestamps;
unmatched completions still have normalized `passed` or `failed` states.
TLA records add `spec`, the selected `size` and `cache_id` (their content id), `workers` (the
engine's threads against `cpus`) and `checkpoint_workers` (the count a TLC checkpoint fixes for a
resume, which also sets a queued resume's `cpus`; null for tlx or without a checkpoint). Their demand uses
the selected size's host config; the resolved size is retained so history-based selection remains
visible after the job ends. Queued snapshots predating that field recover their selected size
from the ledger. TLA outcomes include `unexpected` for a completed check that disagrees with
its expectation. Noncacheable resubmissions preserve the job URL while logs follow the new attempt.
TLA states and outcomes also include `paused`; a pause releases its admission. The versioned CLI
uses protocol 5 and provides `wrq tla resume ID [--size S] [--timeout T] [--memory G]`.
A paused job's record carries `pause`: its `kind` and `text`, and for a cap stop `tla` (the cap,
the running time, the probe and the estimate); `state` stays `paused`. A paused job's `outcome` is
`{"Paused":{"kind":"cap","text":"..."}}`, the kind being `requested`, `cap`, `interrupted` or
`resume_failed`. A job the memory limit stopped with a kept checkpoint is `paused` with outcome
`Oom` and no `pause`. Protocols 3 and 4, which carried the text alone, are refused with
an update message and protocol 2 requires an update. Runner observations carry
sequenced level and heartbeat facts, persisted idempotently in coordinator SQLite.
OOM keeps exit 137. Resume preserves the content id, queues a fresh attempt
first, and copies the checkpoint on its owning host. Timeouts count known running time across
attempts, excluding queue and pause intervals; an explicit timeout must exceed that time.

### Forgejo source records

The versioned client `status` and `ls` job records include `forgejo`, null for other jobs and
older records. It carries `forge` (`forgejo`), `repo_id` and global `run_id`, `project` (the
resolved `owner/name`, or `repo-<id>` until the lookup or an early one-job log message supplies it), `commit` (first eight characters), `run`
(the repository's run number), `ref` (Forgejo's `prettyref`), `run_url`, `title` and
`resolved_repository`. Run fields are null until looked up. Metadata resolution is asynchronous;
lookup failures do not prevent placement and are retried until the job ends. The log fallback needs no token scope; a successful repository lookup takes precedence and sets `resolved_repository`. This record is in the generated client
contract; the prototype page display records do not yet expose it.

## Stats overview

`GET /api/v1/stats` returns `overview` with the same filters and aggregates as `names`. Every overview
row has a non-null Stats `project`. Container rows group by project and job `name`; TLA and Quint
rows group by project and kind, with `name`, declared and peak memory, and memory ratio set to null.
Only groups with matching jobs appear. `latest_job` is the job that ended last in the filtered group.

A job's Stats project is its source project unless it is Forgejo CI. CI uses `<repository name> ci`
(without the owner), using the name known from any retained job of that repository, or `repo-<id> ci`
if none is known. The same names are used for filter choices and the exact `project` filter (for
example, `?project=ruex+ci`). Omitting `project` selects all projects; `project=` selects only the
empty project.

## Run history

`GET /api/v1/history/runs` needs `project`, `job` and `configuration` (400 without them) and takes
these filters, all exact: `outcome` (`passed`, `unexpected`, `timeout`, `error`,...), `complete`
(`true` for runs the engine finished, `false` for partial ones), `engine` (`tlx`, `tlc`,...) and
`comparable` (`true` or `false`). Each run is its history entry with `comparable` added: whether
its spec and configuration hashes equal the **reference**, which is the `spec` and `config` hash
the request gives (a hash left out is not compared), or the newest run's two hashes when it gives
neither. A run kept from before the hashes existed is not comparable with a given hash. The
answer names the `reference` it used; `comparable` filters on the flag, so
`spec=<hash>&comparable=true` lists the runs comparable with that spec. A run's `series` is not in
the list; fetch it from its own route. `wrq tla runs JOB --configuration CFG [--project P]
[--outcome O (`paused` or `at_cap` for a pause)] [--complete B] [--engine E] [--spec H] [--config H] [--comparable B] [--json]` and
`wrq tla series RUN` send the coordinator verbs `runs` and `series` that these routes ask for,
and print the same JSON with `--json` (`series` always prints it).

## Logs

| Request | Response |
| --- | --- |
| `GET /api/v1/jobs/:id/log?from=N&count=M` | `{from,count,total,lines,streams,sequences,newlines,ended,reset}` |
| `GET /api/v1/jobs/:id/log/search?q=TEXT&limit=200` | `{q,matches,total_matches,scanned,ms}` |
| `GET /api/v1/jobs/:id/log/raw` | Merged text download; `?stream=stdout` or `?stream=stderr` selects one stream |
| `GET /api/v1/jobs/:id/tail?from=N` | SSE `data:` batches with the window shape; default starts at the current end |

The prototype's `lines` stays an array of strings. The parallel `streams` array marks each as
`stdout`, `stderr` or `marker`; `sequences` carries durable runner sequences and `newlines`
records whether output ended in a newline. Raw downloads preserve that termination. Retained
records are in runner timestamp order; omitted intervals appear as markers in merged output.
Stream-only downloads exclude markers. Window indexes count retained records, including markers,
from zero; they are distinct from durable sequences. `from` clamps to total; `count` defaults
to 100 and caps at 2000. Empty and queued logs return empty windows.

Search is case-insensitive literal text. It scans the whole retained log and reports an exact
total while returning at most `limit` indexes (default 200, cap 1000). Empty queries match nothing.
Windows/search stream the runner's atomic JSON snapshot, keeping one record plus the bounded
result; downloads use a bounded channel. In pool mode the coordinator refreshes atomic on-disk
snapshots from the owning runner. There is no in-memory line index.
Scans take time proportional to retained log length; the coordinator loop remains available.

Tail batches cap at 2000 records and poll every 100 ms when idle. Comment heartbeats keep the
connection writable; end of an ended log closes it. Reconnect with `?after=SEQUENCE` using the
last delivered sequence to avoid repeats across head/tail retention (`after` takes precedence
over `from`). `reset: true` marks a moved window or omitted sequence interval. On expiration or
storage failure after headers, an SSE `event: error` gives `{error}` and closes the stream.
Disable reverse proxy response buffering for this route (`X-Accel-Buffering: no` is sent).
