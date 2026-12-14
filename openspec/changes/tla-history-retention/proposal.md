## Why

#87 step 2 of 3: the run history of step 1 grows with every TLA run and level series, so it needs
limits that the operator sets in the host config, and the disk it uses must be visible.

## What Changes

- The host config gains a `[history]` table: `keep_runs` (default 50) and `max_disk` (default
  1 GiB).
- When a run settles, the coordinator drops the runs of its key beyond the newest `keep_runs`,
  never the latest complete run nor the longest run. When the stored entries and series together
  still exceed `max_disk`, it drops the series of the oldest runs first and their entries only
  after no series is left to drop.
- `wrq status --json` carries the history's disk use and cap on each TLA or Quint job's
  `progress`, and the HTTP `/api/config` view carries it beside the host config.
- The `Store` gains `history_use`, `stored_runs`, `drop_series` and `drop_runs`.

## Impact

`wrq-core` (host config), `wrq-coordinator` (store, observation, `status`, HTTP). No wire change
apart from `progress.history`, which is new and optional.
