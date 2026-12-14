## Why

GitHub settings must be deployable and validated independently of GitHub intake (#1569, part of
#1568 and #1547).

## What Changes

- Accept and retain `github` tables by forge name, with file references for credentials.
- Report GitHub forges on the Hosts page without enabling polling or launching jobs.

## Capabilities

### Modified Capabilities

- `host-config`: GitHub table keys, validation and configured status.
