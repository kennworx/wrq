## Why

Issue #963 lends idle TLA CPUs as a pool to container and CI jobs (`lend_tla_as_pool`). Part A (!1096) admits borrowers and plans reclaim and growth in the ledger. Part B (#1098) carries the plans out on the live host, so the switch is safe to turn on: a TLA or Quint job is never held back by CPUs it could have by moving borrowers, and never starts on an id a borrower may still hold.

## What Changes

- The coordinator reclaims at run time: `docker update --cpuset-cpus <tests pool>` on every container of every borrower, sidecars included (container jobs only), before the TLA or Quint job is admitted on its ids. A borrower is never stopped.
- When a TLA or Quint job ends, each borrower gains newly idle ids allowed by its required core kind.
- New borrowers start on tests CPUs and move to TLA CPUs only after start returns and they are still lent. Reclaim does not wait for a known safe start, even when maintenance is due. It waits and retries when an update fails or a legacy start's cpuset is unconfirmed; an exited container counts as moved.
- A CI job is never admitted to the lent pool (Manager decision on #1098, after review F4 of !1104); lending to CI is #1105.
- Switching `lend_tla_as_pool` off admits no new borrower; running borrowers stay reclaimable and grow until they end.
- Applied and failed reclaims are counted for the metric store and shown in Stats.
- A host in a host pool cannot enable the switch yet: its reclaim would have to reach a remote runner.

## Capabilities

### New Capabilities

- `lent-pool`: reclaim, growth, failure handling and switch-off of the lent TLA pool.

### Modified Capabilities

- `container-runner`: move a job's containers to another cpuset.
- `host-pool`: refuse the lending switch on a pool host.

## Impact

The ledger (next reclaim, reclaim counter, waiting reason), the runner (`Runner::set_cpuset`, CI control), the coordinator's tick and allocation snapshot, and pool loading.
