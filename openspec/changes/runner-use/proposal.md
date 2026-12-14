## Why

The runner took 360 MB and 28 percent CPU nearly idle (#384). The fixes of #407 and !422 bound what it costs; this step lets the owner see what the runner uses without Arcane, and holds the bound in the gate so it cannot slide back.

## What Changes

- The runner reads its own resident memory and CPU time (its own and that of the `docker` calls it has waited for) from `/proc/self` and averages the CPU since the service began to count. The verb `version` answers it as `runner_usage`.
- `wrq status --runner` prints it as one line: `runner uses 52.3 MiB and 1.2% CPU averaged over 3h 12m`.
- `GET /api/status` carries the same line as `usage`; the Hosts page ends with it.
- The gate holds the idle runner to its bounds on the fake Docker (`runner_use_tests`): a ledger of 2,000 ended jobs answers the job list 100 times without the process's peak memory growing by 20 MiB, and a service with 1,337 ended and 3 running jobs stays under 100 MiB and, optimised, 3 percent CPU (25 percent in the debug build the gate runs).

## Capabilities

### Modified Capabilities

- `client`: `status --runner`.
- `coordinator-api`: `usage` in `/api/status`, `runner_usage` in the `version` reply.
- `web-queue`: the Hosts page ends with the runner's use.

## Impact

`wrq-coordinator` (`usage.rs`, the `version` verb, `/api/status`), `wrq-cli` (`status --runner`), `ui` (Hosts footer), `GLOSSARY.md`, `docs/pve-operator.md`, `crates/wrq-coordinator/API.md`. No protocol bump (`runner_usage` is an optional field of the response).
