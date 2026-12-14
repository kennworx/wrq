## 1. Runner exclusion

- [x] Observe the overlap regression fail on the old runner.
- [x] Fence destructive upkeep and starts by attempt and reusable resource name; keep explicit cleanup and version-switch quiescence.
- [x] Add queue-run regressions for overlap, changed ownership and periodic orphan recovery.

## 2. Durable reservation storage (#1844)

- [x] Store reservation name, exact owner evidence and time in the runner state root without wiring production callers.
- [x] Verify compatibility with old state, exact reopen, failed writes and mismatched or stale release.

## 3. Restore the start fence (#1849)

- [x] Restore existing names at runner open, refusing unreadable storage.
- [x] Verify matching project claims and Compose attachments are refused before reuse, without blocking unrelated names.
