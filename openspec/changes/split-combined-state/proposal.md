## Why

A combined state cannot be opened as a pool without converting its queue and preserving the original runner's reservations (#1355).

## What Changes

- Prepare separate coordinator and runner trees from a read-only offline snapshot.
- Keep reservations on the original runner, and document cutover and rollback.

## Modified Capabilities

- `host-pool`: Import a combined state before starting a pool.
