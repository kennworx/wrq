## Why

Operators need to inspect and request runner version builds without bypassing the checked branch or the durable build queue (#1215, part of #1166).

## What Changes

- Add generated HTTP operations for update status, check, build progress, and operator controls.
- Persist a hold on scheduled checks. Keep apply and rollback unavailable until #1168.
- Leave the CLI and its waiter to #1219.

## Capabilities

### New Capabilities

- `runner-update-api`: HTTP operations for observing and controlling runner updates.

## Impact

Combined coordinator/runner HTTP API and state volume. No new credentials or automatic build policy.
