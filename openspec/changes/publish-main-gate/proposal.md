## Why

Runner self-update needs gate evidence for the exact merged commit, not the head tested before a rebase (#1206, part of #1166).

## What Changes

- Publish `gate/main` from a low-priority Forgejo Actions workflow on push to `main`.
- Cancel superseded workflow runs and leave the update policy fail-closed.
- Guard manual and automatic runner update switches while Forgejo one-jobs are active.

## Capabilities

### New Capabilities

- `main-gate-publisher`: Exact-commit gate evidence for the runner update check.

## Impact

Forgejo Actions, wrq CI admission, the update apply path and the operator rollout. No changes to the status reader or automatic-update default.
