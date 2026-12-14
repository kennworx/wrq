## Why

A Manager cannot stop a surplus job without access to its submitting worktree (#1306).

## What Changes

- Add a file-backed Manager credential for cancel, pause, resume and scoped bulk cancellation.
- Attribute Manager controls to the Manager in the job note and coordinator log.

## Capabilities

### Modified Capabilities
- `client`: authorize Manager job controls without changing ordinary worktree ownership.

## Impact

The coordinator host config, CLI and HTTP contract gain optional credential support. Job mounts and daemon access are unchanged.
