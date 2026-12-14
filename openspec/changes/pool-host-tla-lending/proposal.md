## Why

A host with `lend_tla_as_pool` can lend idle TLA CPUs in the combined service, but the same host config cannot be loaded in a pool. The coordinator needs to place jobs using each host's own lent pool and have that host's runner move borrowers before using reclaimed IDs for a model job.

## What changes

- Apply lending, growth and reclaim to each host's ledger and runner, not to the coordinator's local ledger or Docker engine.
- Keep the existing lending rules, including staged CI lending where enabled and reclaim before a model job thaws. Do not enable load freezes or change tests-pool load admission as part of this change.
- Remove the pool host config refusal and update the operator guide only once the pool path is safe to enable.

## Impact

[#1351](https://git.pve.local/sergey/wrq/issues/1351) supersedes the single-host-only restriction in `lend-tla-as-pool` and `pool-host-load-admission`. The change touches host placement, runner execution and recovery. The work is split at those boundaries; this first step records the design, with no runtime change.
