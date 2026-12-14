## Why

A paused check can sit unattended because status and list output name the phase but not the decision or the command. See [#1660](https://git.pve.local/sergey/wrq/issues/1660).

## What Changes

- Share one pause report between CLI listings and the run/wait verdict.
- Include cap stops in the human-readable paused list; preserve JSON selection and leave the page unchanged.

## Capabilities

### Modified Capabilities

- `client`: Report the next action and checkpoint retention for paused checks.

## Impact

CLI text output and optional HTTP list facts; no wire break or scheduling change.
