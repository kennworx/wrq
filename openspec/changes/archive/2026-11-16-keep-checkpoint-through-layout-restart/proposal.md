## Why

Issue #111: tlx can remove a completed checkpoint while restarting to widen its
state layout. Stopping on a log line can then leave a capped attempt without
recoverable files.

## What Changes

- Preserve each observed, committed tlx checkpoint with verified hard links on
  the attempt's filesystem, replacing the previous snapshot only after verification.
- Allow eleven minutes after the running cap for the next verified tlx checkpoint, then
  stop using the latest snapshot or report explicitly that none was retained.
- Report the selected checkpoint and its age and recover through the existing
  durable host checkpoint and explicit resume paths.

## Impact

Shared TLA supervision, checkpoint selection, settlement diagnostics, regression
fixtures and runner documentation. Quint uses this same supervisor. No tlx change.
New TLA and Quint image revisions bundle the updated supervisor for normal jobs.
