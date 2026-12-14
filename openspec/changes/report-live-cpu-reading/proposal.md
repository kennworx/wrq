## Why

In #1661, Forgejo attempts that had exited were still listed as Running while quota cleanup retried. An old or missing CPU reading should not look like idle CPU.

## What Changes

Keep the time a live CPU rate was measured, show missing or stale CPU readings as unavailable in the page and `wrq status`, and report cleanup-pending attempts as Stopping without releasing their reservations.
