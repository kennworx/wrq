## Decision

Deserialize `StartedAt` alongside `FinishedAt`. Only extend the existing ended-status check:
`stopped` must be non-running and have valid timestamps with a nonzero start and finish after
start. Parse RFC3339 times rather than comparing strings, preserving submillisecond precision
and accepting equivalent offsets. Existing `exited` and `dead` behavior stays unchanged.

Keep OOM, host faults and saved stop reasons at their existing precedence. A created or
unfinished non-running container retains the interrupted-start error; a running main service
continues observation.

## Verification

Use the three partial inspect states recorded in #44 comment 65322, supplying a documented
synthetic start time and the normal inspect envelope. Add a synthetic created response and
invalid/incomplete stopped cases. Assert passed, failed, OOM and timeout outcomes and unchanged
stop-reason precedence. Run a failing regression first, then targeted nextest, clippy, gate and
format. No access to the CI host; #44 owns that verification after this merges.
