## Why

A refused CPU quota slice removal crashed the runner when Forgejo task containers left exec-session processes behind (#1487).

## What Changes

- Retry refused quota removals without exiting the runner.
- Remove leftovers within the ended attempt's owned quota slice.
- Allow disabling the helper with saved quota state.
