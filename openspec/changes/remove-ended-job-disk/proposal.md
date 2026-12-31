## Why

Issue #254: on 2026-11-17 the job host's Podman volume filled to 99% and wrq's runner crashed twice. Attempt
directories held 218 GB, mostly the engine state of ended and cancelled model checks (copied out of the
container, then copied again as a checkpoint), and an ended job's checkpoint was kept for good. The owner's
order: after every run wrq removes what it created for it, in the code path that settles the outcome, and
keeps only what a user keeps on purpose (a paused job's checkpoint; the outcome record, log and archive
within their retention). Maintenance is the backstop for what a crash left behind.

## What Changes

- A job that ends keeps no checkpoint unless it is paused: the coordinator clears it, stops naming it, and
  a runner prunes the snapshot of an ended attempt once the coordinator names none.
- An ended TLA or Quint attempt drops the engine's directories of its copied state (`scratch`, `recover`,
  `emit`) when its containers are cleaned up, and maintenance repeats that for attempts that ended earlier.
  Its engine log, facts and series files stay with its outcome record.
- The operator guide says what stays on the host after a run.

## Capabilities

### Modified Capabilities
- `container-runner`: cleanup of an ended model check also removes its copied engine state.
- `tla-execution`: only a paused job keeps a checkpoint.

## Impact

`crates/wrq-runner` (`lifecycle.rs`), `crates/wrq-coordinator` (`coordinator.rs`, `model.rs`,
`pool_service.rs`, `runner_service.rs`), the operator guide.

## Non-goals

The free-space guard (floor, admission, `wrq status`, Hosts page) and the cause of the 270 GB container
layer are steps 2 and 1 of #254. Copying less out of the container is not done here.
