## Why

The owner's line on #348 (comment 83628, 2026-11-19): independent of any test, maintenance sweeps an object
labelled `wrq.job=<id>` whose job is ended or unknown **10 minutes** after the job was last seen, and never an
object of a running, paused or frozen job. On main the orphan grace was 60 s and counted from the object's
creation only. So an object of a job that had just ended, made more than a minute earlier, was swept at the next
maintenance. So was an unknown job's object one minute old. The owner found 34 wrq-labelled volumes, 2 exited
containers and 3 networks left on the job host, which the ending cleanup and this sweep together must not leave.

## What Changes

- The default orphan grace is 10 minutes.
- The grace counts from the later of the object's creation (`wrq.created`) and its job's end, when the runner
  holds that job's ended attempt; a job the runner does not know counts from the creation.
- Runner tests on the fake Docker prove the line: nothing labelled with a job survives any ending but the shared
  caches, the 10-minute sweep of an ended and of an unknown job, and no sweep of a running or frozen job.

## Capabilities

### Modified Capabilities
- `container-runner`: the sweep's grace is 10 minutes from the job's end or the object's creation.

## Impact

`crates/wrq-runner` (`model.rs`, `retention.rs`, `tests/cleanup.rs`), `crates/wrq-fake-docker` (`pause`,
`unpause`, a memory kill, `State.Running` of a paused container).

## Non-goals

The ending cleanup is unchanged: the tests show it already removes everything labelled with the job but the
persistent volumes at every ending.
