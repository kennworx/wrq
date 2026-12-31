## Why

Issue #268: the coordinator kept the input of every ended job (its tree and `.tar.gz` under
`archives/`) for as long as the job's attempt directory existed, so on the job host it held 427 MB in 41,889 files
for finished jobs and grew with every submission. The owner's order (2026-11-18): drop a job's input as soon
as the job has ended; wrq does not restart a finished job.

## What Changes

- An input is needed only by a job that has not ended. The retention pass no longer keeps the input of an
  ended job because its attempt directory still exists.
- The coordinator also removes the input right when a job ends (a settled attempt, a cancelled queued or
  paused job, a lapsed foreground lease, a lost host), after the ending state was saved.
- A paused job keeps its input for `wrq tla resume`; cancelling it ends it and removes the input. Jobs with
  identical input share one tree, kept until the last of them has ended.
- The operator guide and `DESIGN.md` say an input lives only while its job has not ended.

## Capabilities

### Modified Capabilities
- `coordinator-api`: the coordinator keeps a job's input only while the job has not ended.

## Impact

`crates/wrq-coordinator` (`coordinator.rs`, `pool_contact.rs`, `service.rs`, `pool_service.rs`),
The operator guide, `DESIGN.md`.

## Non-goals

A runner on another pool host keeps its own copy of an input for the life of the attempt's record
(`retention_age`); changing that retention is a follow-up.
