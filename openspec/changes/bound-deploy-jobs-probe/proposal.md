## Why

On the job host, deploy's Forgejo one-job check times out transferring roughly 49 MB of ledger history and refuses even when no one-job is running (#1386).

## What Changes

- Ask the target coordinator for a server-filtered listing without ledger history.
- Make the listing's deadline configurable and identify the timed-out request in the refusal.

## Capabilities

### Modified Capabilities

- `runner-deployment`: Live deploy checks a filtered listing under a configurable deadline.
