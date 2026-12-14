## Why

A Worker's gate built the wrq client into each Worktree's `tmp/wrq` (minutes per Worktree) and failed when that build was older than the runner's protocol. #426 serves the runner's own client and `wrq self-update` installs it; `just ci` has to prefer that installed client and a deploy has to say how it reaches the hosts.

## What Changes

- `just ci` looks for the client in the order `WRQ_BIN`, `wrq` on `PATH`, `./tmp/wrq`, and builds only when none exists.
- A client of another protocol than the runner's is refused with exit 64 as before and the message names `wrq self-update`; with `WRQ_CI_SELF_UPDATE=1` the gate runs `wrq self-update` itself, says so in its log and probes once more. It never builds a client for that.
- `just runner-deploy` ends by printing `wrq self-update` for the hosts that carry a client.
- The operator guide gives the one command that installs the client on the Orca host.

## Capabilities

### Modified Capabilities

- `ci-runs`: the client lookup order and the mismatch handling.

## Impact

`just/scripts/ci-via.sh`, `just/scripts/runner.sh`, their tests, `just/README.md` and `docs/pve-operator.md`. No Rust or wire change.
