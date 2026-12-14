## Why

At a quiet output cursor, replay reopens and decodes the same retained attempt on every 25 ms check and wakes the coordinator even when the job has not changed (#1658). On a disposable queue with 100 running and 7,000 ended jobs, six clients at EOF drove about ten full scans each per request.

## What changes

- Answer ordinary in-progress cursors from the published job view instead of asking the coordinator loop.
- Index a validated local attempt snapshot on first use and seek to the requested record while that file version is retained in a bounded cache.
- Keep the wire shape, poll deadline, placement policy, retained-log faults, expiry notices and legacy fallbacks.

## Capabilities

- Modified: `client`.
