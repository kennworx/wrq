## Why

Operators need one page to check, build and apply a runner version and see its outcome (#1169, part of #1166).

## What Changes

- Add `/updates` with the running version, checked head, build progress and recent version history.
- Use the existing update verbs. Stop before applying a schema-changing staged version and ask for explicit confirmation.
- Show the update hold and autoupdate policy separately. The policy is read-only; configuring or executing it is a separate change.

## Capabilities

### New Capabilities

- `runner-updates-page`: Inspect and manually update the runner from the web UI.

## Impact

The coordinator serves a new UI route and adds optional fields to the existing update API. There are no new update verbs or store changes.
