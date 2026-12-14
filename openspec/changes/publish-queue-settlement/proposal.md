## Why

A job that the ledger has ended can remain in the published Running list while the coordinator finishes the rest of its pass. The page and `wrq ls` do not identify how old the list is (#1615).

## What changes

- Publish a fresh queue snapshot at durable settlement, without waiting for later work in the coordinator pass.
- Report the snapshot age on the page and `wrq ls` without changing the existing list shapes.
- Bound recent sample lookups by job and time, and compute run-history disk totals only on the configuration read.

## Capabilities

- `coordinator-api`: Publish the settled state to the snapshot readers.
- `client`, `web-queue`: Identify the age of the list being displayed.

## Impact

No admission policy, ledger schema or protocol version changes. The metric store adds a covering index.
