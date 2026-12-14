## Why

#86 step 3, the last: the supervisor already samples tlx's output and the filesystem snapshot,
but nothing names the ten second tlx resolution, flags TLC's once-a-minute lines as coarser, or
checks under Docker that a paused and resumed run keeps one series.

## What Changes

- The tlx command asks for `-progress`, and the supervisor's heartbeat and tlx's resolution are
  one named ten second interval; TLC's resolution is sixty seconds.
- Every level record carries `coarse`, true when its engine prints progress less often than
  tlx's ten seconds (TLC), beside `resolution_ms`.
- A Docker-backed check, `series_continues_across_pause_and_resume`, pauses a fake-engine run at
  its cap and resumes it: one series, the resumed part appended, no duplicate row.
- The TLA execution guide describes the fact spool instead of the removed SQLite database.

## Impact

Supervisor, series record (a new field with a default, so older records still read), tests,
the `tla-execution` spec and `docker.compose/TLA.md`. No tlx change.
