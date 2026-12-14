## Why

The host config is read only when the runner starts, so a change to a size, a CPU list or `may_borrow` means a restart, which puts every running job at risk. Step 1 of #292 (live reload of the runner) lets the runner read the file again while it runs, without touching the jobs.

## What Changes

- `wrq reload` (the coordinator verb `reload`) and SIGHUP make the running service read its host config file again. The ledger takes the new sizes, CPU lists, memory and `may_borrow` for jobs admitted afterwards; running jobs keep their CPUs and memory.
- A file that does not parse, or breaks a host config rule, is refused with TOML's line or the rule's own message, and the running config stays. `wrq reload` exits 64 with that reason; a SIGHUP logs it and the service goes on.
- A service without a single host config file (the pool coordinator) refuses `reload` with a line saying so.
- The version switch (exec into a new binary) is not part of this change; it is steps 2 to 4 of #292.

## Capabilities

### Modified Capabilities

- `host-config`: a running service reads the file again.
- `client`: the `reload` command.

## Impact

`wrq-coordinator` (`reload`, `Coordinator::config_path`, `serve`), `wrq-cli` (`Command::Reload`, SIGHUP in `serve`), `docs/pve-operator.md`, `crates/wrq-coordinator/API.md`. No protocol bump: `reload` is a new verb, and an older runner answers `unknown vm verb reload`.
