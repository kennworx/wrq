## Why

A Forgejo one-job printed only that its poller started, stopped and received no task. Without claim tracing, wrq reported a missing task identity as an error instead of ending the local job without a task conclusion (#1453).

## What Changes

- End the wrq job locally on a complete info-only no-task report, without treating it as a confirmed claim refusal.
- Verify that a runner version switch adopts a started one-job even if the next Forgejo poll still lists its handle.

## Capabilities

### Modified Capabilities

- `forgejo-ci-job`: Settle an info-only no-task report and preserve the existing admitted-handle boundary across the switch.

## Impact

Forgejo attempt cleanup, coordinator settlement and fake-Docker tests. No new retry, Forgejo write, or configuration.
