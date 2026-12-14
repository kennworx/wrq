## Why

The coordinator needs to discover waiting Forgejo CI jobs before later work can admit them to the ledger.

## What Changes

Add host settings and a waiting-job lookup that excludes already seen handles and running jobs. Credentials are read from a restricted host file. Starting CI jobs and scheduling repeated polling are later steps of #63.

## Capabilities

### New Capabilities

- `forgejo-poller`: Discover waiting Forgejo CI jobs.

### Modified Capabilities

None.

## Impact

Host configuration and coordinator code gain Forgejo polling support. No runner registration or Forgejo configuration is changed.
