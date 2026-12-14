## Why

A queued job can need an image before it reaches its first preparation check. Advisory observations and pass-start queue snapshots do not exclude concurrent intake.

## What Changes

- Add a combined-service registration boundary for prospective image sweep candidates and queue intake.
- Leave legacy removals and split runners unchanged; the 24-hour rule is a separate change.

## Capabilities

### Modified Capabilities

- `image-retention`: reserve prospective deletions against queue uses through settlement.

## Impact

Combined coordinator and runner-local sweep reservation records. No configuration or protocol changes.
