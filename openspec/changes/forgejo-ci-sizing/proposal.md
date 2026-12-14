## Why

Forgejo jobs need their requested resources in the queue instead of a fixed profile (#151).

## What Changes

Configure offered CPU and memory values and defaults, select a profile from runs-on labels, and pass it to the CI request. Expose registration labels as data.

## Capabilities

### New Capabilities

- `forgejo-ci-sizing`: Select CI resources from workflow labels.

### Modified Capabilities

None.

## Impact

Host configuration and coordinator CI placement; no registration is performed.
