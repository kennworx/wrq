## Why

#87 step 1 of 3: the owner wants the history of earlier runs of the same configuration from the
same project, with all data collected, and #57 (size choice) needs the same data, so there is one
history. Nothing stores it yet.

## What Changes

- The coordinator's `Store` gains `record_run`, `runs` and `run_series`: an entry per run keyed by
  `(project, job name, configuration)`, and the run's level series as a separate compressed
  record linked to it, so listing runs never reads a series.
- A job remembers, for its entry, the hashes of its package (sources, and configuration with the
  checker's options), the first attempt's start and the time it spent paused.
- The entry is written when an attempt settles (ended or paused) and replaced when a paused run
  settles again, so a resumed run is one entry. A cache hit never reaches it.
- The SQLite store gets a versioned migration (`user_version` 1) that adds the tables to stores
  that predate them.

## Impact

`wrq-coordinator` (store, job record, observation) and `wrq-core` (exports `sha256`). No wire
change apart from the job record's new `run` field. Retention, the listing API and the page are
the next steps of #87.
