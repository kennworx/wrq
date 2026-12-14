## Why

Gitea assigns work by labels, not by the admitted job's identifier (#1522).

## What Changes

- Prepare and start one ephemeral runner from a Gitea queue head and an admitted subset-safe grant.
- Provide idle withdrawal for callers that already have a claim fence and evidence.
- Let an explicit caller verify a claim, reattribute its reservation, and shrink the grant.
- Leave production startup unchanged. Gitea live fencing, settlement, and production binding were dropped; future forge binding is for GitHub under #1568.

## Capabilities

- `gitea-ci-launch`: launch, guarded withdrawal, and caller-invoked claim reconciliation.
