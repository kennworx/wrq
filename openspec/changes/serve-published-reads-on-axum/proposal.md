## Why

Continue #1743 with #1807: make capabilities and queue status available on the opt-in private listener without changing the client contract.

## What changes

- Mount only the existing generated `clientCapabilities` and `clientQueueStatus` operations.
- Reuse the published reads and the private listener's bounded read dispatch. Leave legacy dispatch, other operations and deployment routing unchanged.

## Impact

Affected capability: `client`. No TypeSpec or generated output changes.
