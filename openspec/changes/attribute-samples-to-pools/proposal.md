## Why

Host totals cannot show the measured use of each CPU pool. #1057 chooses to record the pool at sampling time rather than join against retained jobs or approximate from allocation gauges.

## What Changes

- Attach the known tests or lent pool to container samples, including CI samples.
- Query the metric store by host and pool without changing the existing host totals. The API and Stats page come in a separate change.

## Impact

Affects the runner's samples, their SQLite storage and retention. Existing samples are not backfilled.
