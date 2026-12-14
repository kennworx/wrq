## Why

A runner version switch tears down the per-job filtering proxy and interrupts active Forgejo one-jobs (#1339). Recovering the socket path does not preserve an existing exec stream.

## What Changes

- Refuse live deploy while the target coordinator reports active Forgejo one-jobs, unless forced.
- Ignore quarantined copies of `ci-sockets` in attempt listings and sweep them once unused.

## Impact

Affects `just runner-deploy`, local maintenance and the operator guide. Does not change other switch paths or the Docker filtering protocol.
