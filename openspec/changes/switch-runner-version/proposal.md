## Why

A new runner version means building an image, removing the container and starting another, which puts every running job at risk, and another project's queue can keep the host busy for hours. Step 2 of #292 lets the owner place a new `wrq` binary in the state volume and have the running runner switch to it in place.

## What Changes

- A version is `versions/<version>/wrq` under the state directory. `wrq reload` and SIGHUP, after reading the host config, look for an executable version newer than the running one (versions compare by the numbers in their names; the running one is `WRQ_VERSION`, else the crate version).
- When there is one, the service stops placing work, drains and saves the ledger as on SIGTERM, then `exec`s the new binary in the same process with the same arguments. Job containers keep running; the new version starts as after a runner stop: its start-up reconcile (on a thread, answering `recovering` meanwhile) adopts them by label.
- The listening socket is handed over (inherited across the `exec`), so a request made during the switch waits and is answered by the new version. The process lock and the page's port are taken again.
- The reload reply names the version (`switching_to`); `wrq reload` prints it. The service logs the version it runs at every start.
- Not in this change (steps 3 and 4 of #292): the manifest check, the readiness timeout with rollback, a refused unreadable ledger, the three-version retention, `just runner-deploy`.

## Capabilities

### Modified Capabilities

- `runner-deployment`: the version switch.
- `client`: `reload` prints the switch.

## Impact

`wrq-coordinator` (`switch`, `Coordinator::switching_to`, `Response::switching_to`, `serve` returns the switch to make, the `libc` crate for close-on-exec), `wrq-cli` (`serve` execs, `reload` output), `GLOSSARY.md`, the operator guide, `crates/wrq-coordinator/API.md`. No protocol bump: `switching_to` is a new optional field and an older client ignores it.
