## Why

#306, step 3: the owner wants to see whether wait time comes from memory, CPUs or lending, and what the host reserves against what its jobs use. The per-name table is in (#324); this step adds the host totals over a window and the per-size table. The coordinator did not keep the CPU and memory a job used over its run, nor when it waited for memory or CPUs, so it keeps them now.

## What Changes

- A job keeps a meter: CPU-milliseconds and MiB-milliseconds of memory used, added at each observation of its attempt (a silence longer than 30 s counts as one step), and the spans in which it waited for memory or for CPUs, noted every 5 s while it waits (200 spans kept).
- `GET /api/stats` gains `totals` over the window: memory and CPU-hours reserved against used, the share of reserved memory never used, idle CPU-hours, and the shares of the time a job waited for memory or CPUs. They ignore the `project`, `kind` and `outcome` filters and count only the runs whose use was metered.
- The Stats page shows the host totals above the per-name table, and a per-size table with the same columns and verdicts below it.

## Capabilities

### Modified Capabilities

- `web-queue`: host totals and the per-size table on the Stats page.
- `coordinator-api`: `totals` in `/api/stats`.

## Impact

`wrq-coordinator` (`meter.rs`, `stats.rs`, `model.rs`, `coordinator.rs`, the two ticks, `API.md`), `ui/src/Stats.tsx`, `just/lib/shots.js`, `GLOSSARY.md`. Job records in the store gain a field with a default, so older stores load.
