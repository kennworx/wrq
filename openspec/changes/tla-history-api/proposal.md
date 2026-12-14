## Why

#87 step 3 of 3: the run history of steps 1 and 2 is stored and bounded, but nothing reads it.
The TLA page and agents need a key's earlier runs, each marked comparable or not, and a run's
level series on demand.

## What Changes

- The coordinator answers two new verbs, `runs` and `series`. `runs` lists the runs of a
  project, job and configuration newest first, filtered by outcome, completeness, engine and
  comparability, each flagged comparable or not with a reference; `series` returns one run's
  level series.
- The HTTP side serves them as `GET /api/history/runs` and `GET /api/history/runs/:run/series`.
- The CLI gains `wrq tla runs` (text or `--json`) and `wrq tla series`.

## Impact

`wrq-coordinator` (verbs, HTTP), `wrq-cli`. Two optional request fields and two optional reply
fields; existing clients are unaffected.
