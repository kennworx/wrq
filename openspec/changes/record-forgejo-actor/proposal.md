## Why

A Forgejo job needs to show who triggered its run, independently of the Git commit author (#1361).

## What Changes

- Record the Forgejo actor and event in the job source, without changing admission.
- Show both facts in `wrq status` and on the job page.

## Capabilities

### Modified Capabilities

- `forgejo-poller`: Record the run trigger during source resolution.

## Impact

Additive job-source fields in the ledger and public views.
