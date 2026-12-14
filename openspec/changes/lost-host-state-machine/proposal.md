## Why

Issue #62 makes the coordinator survive a lost host. Step 1 (issue #140) is the pure rule set,
before any runner or Docker code calls it: when a host is silent or down, what happens to its
queued and running jobs.

## What Changes

- Add the host state machine (up, silent, down) over a state value and explicit time inputs.
- Add the lost-contact rule for running jobs: kept for a grace period, then `error: host lost`
  with a hint to resubmit, or settled from containers and files when the host returns first.
- Let the pool tell a queued job where it can go: another eligible host, or a stated reason
  for staying queued (a pinned TLA job waits for its host and is never moved).
- Add host-config times `contact.silent_after`, `contact.down_after`, `contact.lost_grace`.

## Capabilities

### New Capabilities

### Modified Capabilities

- `host-pool`: contact states, placement around silent hosts, lost contact.
- `host-config`: the three contact times, with defaults.

## Impact

Touches `wrq-core` only (`host_contact`, `pool`, `host_config`) and their tests. The coordinator
loop that feeds answers and ticks, and the runner-side restart rules, are steps 2 and 3 of #62.
