## Why

Review of #55 found incorrect property matching, missing legacy selected sizes, stale-attempt replay on explicit resubmission, and output backpressure blocking the supervisor's cap.

## What Changes

- Parse the diagnostic's property-name field.
- Recover old queued sizes from the ledger and use main's retained Job.size.
- Persist a new attempt number before requeueing noncacheable content, routing recovery and logs to that attempt.
- Forward logs with bounded memory outside the timer and bound the final output drain.

## Impact

TLA settlement, ledger snapshot reads, coordinator admission/recovery and logs, supervisor output and checker image revision. Checkpoint pause/resume remains #56.
