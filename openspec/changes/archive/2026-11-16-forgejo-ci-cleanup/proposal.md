## Why

A one-job stopped by the backstop can leave its task containers and volumes on the host.

## What Changes

- Attach Forgejo task containers to the CI job's labelled network.
- Remove task containers after the one-job ends and retain task-mounted volumes.
- Report names, creation times and mounting containers of volumes left behind and the possibility of resources created before a container.

## Capabilities

### New Capabilities

- `forgejo-ci-cleanup`: cleanup of a stopped Forgejo one-job's task resources.

### Modified Capabilities

## Impact

The container runner cleans task resources before removing its labelled network.
