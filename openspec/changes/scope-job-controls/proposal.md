## Why

Job controls must respect the submitting worktree while reads remain open (#626).

## What Changes

- Scope cancel, priority, pause and resume to the caller's worktree on the shared coordinator path.
- Treat a request without a worktree as the owner/Manager class pending a credential decision.
- Refuse `cancel --all` in the CLI until that credential exists.

## Capabilities

### New Capabilities

### Modified Capabilities

- `client`: Scope job controls to the caller's worktree.

## Impact

CLI controls and coordinator requests; no authentication or read restrictions are introduced.
