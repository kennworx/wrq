## Why

A model result can have references from more than one worktree or declaration name. A scoped read can show the reference, which does not necessarily select the same inputs. See [#1672](https://git.pve.local/sergey/wrq/issues/1672).

## What Changes

- Carry the original selection separately from the display name and worktree in status, list and wait records.
- Keep the field optional and leave scoped display and visibility unchanged.

## Capabilities

### Modified Capabilities

- `client`: Expose the original selection of a job without changing scoped display.
