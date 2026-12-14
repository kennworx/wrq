## Why

Issue #1433 distinguishes a refused exact-handle claim from a CI failure and prevents an incomplete view of Forgejo's waiting jobs from suppressing admission indefinitely.

## What Changes

- Settle confirmed claim refusals as cancelled, without looking up another site's task.
- Requeue only jobs that a complete waiting poll withdrew before admission, when Forgejo lists them waiting again.

## Capabilities

### Modified Capabilities

- `forgejo-ci-job`: Settle a confirmed claim refusal separately from task outcomes.
- `forgejo-poller`: Recover a queued job from a false omission.

## Impact

Coordinator, one-job logs and cleanup, and durable Job records. Existing records default to no refusal or withdrawal evidence.
