## Why

Step 2 of #292 switches the runner to a newer `wrq` in the volume with nothing between a bad binary and the jobs' runner: a version built for another protocol, one that cannot read the ledger, or one that hangs while reconciling ends or freezes the service. Step 3 checks a version before the switch, goes back when the new one does not become ready, and keeps only the versions worth keeping.

## What Changes

- A version has a `manifest.toml` beside its binary (`version`, `protocol`, `ledger_schema`). `wrq reload` and SIGHUP check the newest candidate before anything changes: the manifest names the directory's version, its protocol can serve the clients of the running one, its ledger schema is not below the ledger's, and its binary, run as `wrq version --check`, reports the same protocol and ledger schema. A version that fails is refused with the reason; the host config is not applied and the runner keeps running.
- `wrq version --check` prints this build's protocol and ledger schema as JSON.
- A version started by a switch must become ready (have reconciled the running jobs) within `WRQ_READY_SECS` (default 120 s). When it does not, or when the service ends in error before then, or when its binary does not start, the version is given up (recorded in `versions/<version>/failed`, logged) and the version before it is `exec`ed back in the same process with the listening socket; a given-up version is not switched to again.
- A ledger of a schema newer than the build reads is refused when opened, before anything in it is touched. A ledger is migrated by the build that opens it, which a switch does only after the check passed and before the new version is ready, so a version that raises the ledger schema cannot be rolled back to the one before it (the guide says to back the ledger up first).
- Version retention follows `runner-volume-launcher`: the newest three, the running version and the newest eligible launcher-compatible version are kept after reconciliation and the launcher interval; an unknown launcher protocol skips pruning.

## Capabilities

### Modified Capabilities

- `runner-deployment`: the check, the readiness and the rollback, the ledger refusal, the retention.
- `client`: `version --check`.

## Impact

`wrq-coordinator` (`switch_check`, `switch_guard`, `Switch` knows how to go back, the store refuses a newer schema, `serve` is guarded), `wrq-cli` (`version --check`), `wrq-core` (`accepts_from` is public), `GLOSSARY.md`, `docs/pve-operator.md`. No protocol bump.
