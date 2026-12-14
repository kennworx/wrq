## Why

Issue #161 (part of #62, before step 3) wires the host-contact state machine that #140 built as
pure code. On main nothing in the coordinator called `Pool::contact`, `Pool::tick` or
`job_contact`, so a silent host never went down and a running job on it never became lost contact.

## What Changes

- Every answer from a runner is a contact event; a failed or timed-out call is a miss; a tick on
  every pass of the service loop advances time with the host config's times.
- A host that is not up takes no placements, so its queued jobs go to other eligible hosts through
  the normal placement; a pinned TLA run waits for its host.
- A running job on a silent host is kept as `lost contact`, then ends `error: host lost` after the
  grace; a returning host settles its jobs from what their containers and files show.
- The job record carries its contact state and the whole seconds of grace left, for a later display.

## Capabilities

### Modified Capabilities

- `host-pool`: the coordinator feeds and applies the host contact state machine.

## Impact

`wrq-coordinator` (`pool_service`, a new `pool_contact` module, the job record, the runner interface
that lets tests use a fake runner) and `Default` for `JobContact` in `wrq-core`. No display.
