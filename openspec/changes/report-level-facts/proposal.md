## Why

#86 step 1 added coordinator storage, but observations still copy a runner SQLite
snapshot into queue state. Step 2 reports sequenced facts to that storage instead.

## What Changes

- Carry level and heartbeat samples as sequenced facts in the attempt envelope.
- Persist reports idempotently through the coordinator Store.
- Replace runner SQLite and snapshot copying with an append-only transport spool.
- Advance protocol 3 to 4 while accepting protocol 3 for one release.
- Check a short fake engine in Docker through coordinator storage.

## Impact

Runner facts, coordinator observation, version negotiation and TLA execution docs.
The remaining sampling and checkpoint resume work is #86 step 3.
