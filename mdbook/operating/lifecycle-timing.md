# Diagnose container delays

To find where a container job spent time, compare the timestamps for one
attempt. In a pool, look for `admitted` and `coordinator_ended` in the
manager service log. Read the other events from the **runner service log**
on the host that ran the job:

```sh
docker --context <host-context> logs <runner-container> 2>&1 | grep -F "phase job=<id> "
```

The VM process proxies through `runner.sock`; its stderr is not the runner
service log. A restart or an error can leave gaps in the events.

A line such as `phase job=<id> name=<phase> ms=<n>` gives a Unix timestamp
in milliseconds, not a duration. The [job record](../reference/job-list-api.md)
uses RFC 3339 timestamps. Convert them to the same units before subtracting,
and check that the manager and runner clocks agree.

## Find the slow phase

| What to measure | Start | End |
| --- | --- | --- |
| Initial queue wait | Job `submitted_at` | `admitted` |
| Handoff to the runner | `admitted` | `runner_start` |
| Main process runtime | `process_started` | `process_exited` |
| Delay before the runner noticed the exit | `process_exited` | `exit_seen` |
| Saving outputs and the outcome | `exit_seen` | `ended_recorded` |
| Cleanup and manager notification | `ended_recorded` | `coordinator_ended` |

Use event timestamps, not log order. The runner reports Docker's
`process_started` and `process_exited` timestamps together when it observes
the exit. The attempt's `ended_at` records the runner's outcome, not when
the manager marked the job ended. A paused attempt need not have a
`coordinator_ended` event.

## Slow startup

`compose_create_begin` and `compose_create_end` bracket Compose creation
and any build it performs. `container_start_begin` and `container_start_end`
bracket Compose start. The main process can start before Compose returns,
so adding these durations to process runtime can double-count time.

`docker_prepare_retry` marks the single retry of a timed-out, idempotent
Docker preparation call. Its `source` identifies the operation without
including labels, options or host paths.

## Slow exit detection

During the first 30 seconds after `attempt.started_at`, each poll emits
`poll_begin` and `poll_end`. Detailed poll and round events stop after
that window, but `exit_seen` and `late_exit` can still appear.

`round_wait_begin` / `round_wait_end`
enclose the shared round read, including waiting for another poll's read. The poll that performs
that read also emits `round_list_begin` / `round_list_end` and `round_inspect_begin` /
`round_inspect_end`; a round with no matching container emits `fallback_inspect_begin` /
`fallback_inspect_end`. `log_capture_begin` / `log_capture_end` measure the log reads before
exit is decided.

The job id on each mark identifies the poll; a shared round's list and inspect
marks appear only under the job that first requested that read, and only if that attempt is
within its 30-second tracing window. A young job can therefore show a wait without the shared
read's marks when an older job initiated it.

Regardless of the 30-second window, an exit seen more than 1,200 ms after Docker's reported
process exit emits one `phase job=<id> name=late_exit` line. It includes the poll entry path
(`service=manager` for `poll_in`, `service=runner` for `poll`), poll start, round creation
and shared-read completion timestamps, and this poll's inspection and log-capture durations in
milliseconds. `lock_ms=unknown` and `sleep_ms=unknown` mean these scheduler waits are not
measured at the runner boundary, not that they took zero time. Round creation can precede the
job's poll, and inspection duration includes shared-read wait and any individual fallback.

## Slow cleanup

`outputs_copy_begin` and `outputs_copy_end` cover all output copies.
If the job returns `/job/state`, `state_copy_begin` and `state_copy_end`
measure that copy within the same interval. Do not count it twice.

The runner saves the outcome (`ended_recorded`) before `teardown_begin`.
Compare `teardown_begin` with `teardown_end` to isolate cleanup, then
compare `teardown_end` with `coordinator_ended` to see how long the manager
took to record completion. A missing event can mean that the operation
never started or did not finish.
