## Why

Operators need to distinguish CI jobs from different named forges, even when the
forges share a kind, repository name or repository id (#1577, part of #1547).

## What Changes

- Show forge identity in job detail and in summaries on a multi-forge host.
- Separate CI Stats by forge and name the forge in repository refusals.
- Document the stopped-service cutover and paired rollback.

## Capabilities

### Modified Capabilities

- `host-config`: operator-facing identity for named CI forges.

## Impact

Adds optional data to existing page and client API records. Leaves placement,
host config syntax, durable job identity and deployed files unchanged.
