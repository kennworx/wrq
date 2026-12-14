## Why

Issue #31 takes the parsed container job and ledger admission from #30 and #29 and executes them
on a local Docker host. Decisions: #15 and #22. Clients and transport remain for #32 and #33.

## What Changes

- Durable attempts with Queued, Running, Stopping and Ended states and all six container outcomes.
- Compose start, resource observation, timeout/cancel, output copying and cleanup by host/job labels.
- Timestamped separate output streams, ruex step markers and bounded head/tail logs.
- Restart recovery, orphan sweeping and age/disk-floor retention of finished attempts.

## Capabilities

### New Capabilities
- `container-runner`: execute and retain one host's admitted container jobs.

### Modified Capabilities
None.

## Impact

`wrq-runner` becomes a library using the local Docker CLI and durable JSON records. Local Docker
acceptance tests accompany pure lifecycle, log and retention tests. No coordinator or CLI changes.
