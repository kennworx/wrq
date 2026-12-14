## Why

After a version switch, the deploy could leave the operator with an inconclusive result. Starting a schema migration on a busy host or reloading from a runner that cannot hand over cooperatively makes recovery riskier (#1235, part of #1231).

## What Changes

- Compare schemas and host load before publishing a version. Refuse a risky migration or a legacy live reload unless the operator explicitly forces it.
- Observe the placed version's readiness, progress and failure markers through reload, and report one final verdict.
- Document the restart-only rollout, retry and manual rollback paths.

## Capabilities

- Modified: `runner-deployment`.

## Impact

`just runner-deploy`, the runner image and state volume it probes, and the operator guide. No wire protocol or queue admission change.
