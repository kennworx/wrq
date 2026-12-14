## Why

#58 step 2 of 2: the level series (#86) and its estimate (step 1) exist but nothing shows them. An
agent waiting on a TLA job sees only elapsed time, and a queued job only that it waits for "CPUs or
memory".

## What Changes

- The TLA kind's `render` (`TlaProgress::render` in `wrq-runner`) turns the latest counters and the
  estimate into one line, for example `12.4M distinct states, eta 9m`; a coarse (TLC) estimate is
  flagged, and a withheld one says why.
- The coordinator works out each job's `Progress` for `status` and `wait`: a queued job's position
  and what it waits for (the ledger's reason, per host in a pool), a running TLA job's counters and
  estimate. The job's JSON carries these numbers as `progress`; `ls` stays the plain list.
- `wrq status` appends the progress to a job's line; the once-a-minute `wrq:` line of `run` and
  `wait` appends it to the running line and names the real obstacle of a queued job.

## Impact

`wrq-runner` (a pure module), `wrq-coordinator` (an additive, defaulted `progress` field on the
job record in `status` and `wait` replies; no protocol bump), `wrq-cli` (text). No UI work: the
HTTP job records do not carry TLA progress yet. The `client` spec and the glossary gain the progress.
