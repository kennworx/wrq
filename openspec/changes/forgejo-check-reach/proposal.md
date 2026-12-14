## Why

Issue #428: the first Forgejo job on wrq failed in the one-job with `lookup git.pve.local ... no such host`, though `wrq forgejo check` said `ok`: the check asks the API from the runner's own container, the one-job runs on another network. With `[forgejo] network` configured, the check must also say whether the instance's host answers on that network, without starting anything.

## What Changes

- `wrq forgejo check` with `[forgejo] network` set prints a `reach:` line: whether a running container on that network has the host of the registration's address (#437: the one a one-job dials, which need not be `api_url`'s) as its name or alias, or Docker's error for a network that is not there, or `no such host`. It exits 1 on the last two.
- Without `network` the output and the Docker calls are as before.

## Capabilities

### Modified Capabilities

- `forgejo-check`: the reach line.

## Impact

`wrq-coordinator` (`forgejo_check`), the fake Docker (containers on a network with aliases), `docs/pve-operator.md`.
