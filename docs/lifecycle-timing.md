# Container lifecycle timing

The coordinator and runner write `phase job=<id> name=<phase> ms=<n>` to their service log.
`ms` is Unix epoch milliseconds, not a duration. Select a job id and subtract timestamps;
use the job record's `submitted_ms` for the start of queueing. Coordinator and runner clocks
must agree when a job runs on another host. In a pool, admission and `coordinator_ended` are in
the coordinator service log; all other marks are in the chosen host's **runner service log**.
`docker --context <host-context> logs <runner-container> 2>&1 | grep -F "phase job=<id> "`
reads that runner's marks. The VM process proxies through `runner.sock`; its stderr is not the
runner service log. These are diagnostic events, not a durable job record; a restart or an error
can leave an incomplete sequence.

For the first 30 seconds after an attempt's `started_ms`, each poll emits `poll_begin` /
`poll_end`; thereafter these detailed poll and round marks stop. The existing lifecycle marks,
including `exit_seen`, are unchanged. `round_wait_begin` / `round_wait_end`
enclose the shared round read, including waiting for another poll's read. The poll that performs
that read also emits `round_list_begin` / `round_list_end` and `round_inspect_begin` /
`round_inspect_end`; a round with no matching container emits `fallback_inspect_begin` /
`fallback_inspect_end`. `log_capture_begin` / `log_capture_end` measure the log reads before
exit is decided. The job id on each mark identifies the poll; a shared round's list and inspect
marks appear only under the job that first requested that read, and only if that attempt is
within its 30-second tracing window. A young job can therefore show a wait without the shared
read's marks when an older job initiated it.

Regardless of the 30-second window, an exit seen more than 1,200 ms after Docker's reported
process exit emits one `phase job=<id> name=late_exit` line. It includes the poll entry path
(`service=coordinator` for `poll_in`, `service=runner` for `poll`), poll start, round creation
and shared-read completion timestamps, and this poll's inspection and log-capture durations in
milliseconds. `lock_ms=unknown` and `sleep_ms=unknown` mean these scheduler waits are not
measured at the runner boundary, not that they took zero time. Round creation can precede the
job's poll, and inspection duration includes shared-read wait and any individual fallback.

`admitted` is the ledger admission, `runner_start` is the start of the runner call.
`docker_prepare_retry` marks the one retry of a timed-out idempotent Docker preparation call;
its `source` names the operation without including labels, options or host paths.
`compose_create_begin` / `compose_create_end` surround Compose create and build;
`container_start_begin` / `container_start_end` surround Compose start. `process_started`
and `process_exited` come from the main container's Docker inspection, and are emitted when the
runner sees its exit, so log line order is not timestamp order. `exit_seen` follows the initial
inspection and log capture. `outputs_copy_begin` / `outputs_copy_end` surround copying all
outputs; when `/job/state` is among them, `state_copy_begin` / `state_copy_end` isolate that
copy. Missing marks mean the corresponding operation did not complete or was not attempted.

`ended_recorded` is the runner's saved outcome, **before** `teardown_begin` / `teardown_end`;
`coordinator_ended` is the coordinator's saved ended state after cleanup. The record's `ended_ms`
is the former, not the time the coordinator published the end. These boundaries overlap with
process execution and do not form a sum without splitting the overlapping intervals.
