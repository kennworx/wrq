## Why

A running Forgejo task can outlive its host's wrq job. A runner restart can also interrupt a workflow even when its containers survive. Operators need to know which result to trust and where to intervene (#1358).

## What Changes

- Prove running cancellation, host loss and runner restart with real Forgejo.
- Guide operators to the Forgejo run after host loss and preserve local interruption evidence if no Forgejo conclusion can be read.
- Require equivalent lifecycle proofs and recovery instructions of future forge adapters.

## Capabilities

### Modified Capabilities

- `forgejo-ci-job`: define settlement and recovery expectations after interruption.

## Impact

No additional credentials, protocol changes or automatic reruns.
