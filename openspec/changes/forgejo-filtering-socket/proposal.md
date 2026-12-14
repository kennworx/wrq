## Why

Forgejo's one-job config pins most task containers using static options. Some creates do not use those options, and a static value cannot represent a future move of a CI job's placement (#1307, part of #1105).

## What Changes

- Mount a per-job filtering Docker socket rather than the daemon socket in Forgejo one-job.
- Set the task container cpuset at create time from the current ledger placement published to the runner. Do not change CI admission or lending.

## Capabilities

### New Capabilities

None.

### Modified Capabilities

- `forgejo-ci-job`: Route one-job Docker calls through a placement filter.

## Impact

One-job container configuration, runner attempt lifecycle, and the Docker HTTP path for Forgejo CI.
