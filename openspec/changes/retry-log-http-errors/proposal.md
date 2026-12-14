## Why

Issue #542 found successful Forgejo tasks whose container jobs ended error because the daemon's log endpoint returned HTTP 404 or 500. A failed log request does not establish the container's outcome.

## What Changes

- Retry a log HTTP 4xx or 5xx once, then retain a diagnostic if it still fails.
- Continue observing the attempt and settle it from the container's state; collect other streams independently.

## Capabilities

### Modified Capabilities
- `container-runner`: distinguish log HTTP errors from corrupt log frames when settling attempts.

## Impact

Runner log collection, the job note, fake Docker and their tests.

## Non-goals

Infer Forgejo task completion or change other log-fault handling.
