## Why

Container jobs (tests) are each pinned to CPU ids of their own, so four 4-CPU tests fill the 16 general CPUs and an idle CPU in one job's set cannot help a busy one. The owner decided on 2026-11-21 (#416) that TLA and Quint keep dedicated CPUs nobody else takes, and that tests share a pool of the general CPUs by proportional CPU weight: one test may use as much CPU as it can while the pool is idle, and under contention the CPUs are split in proportion to the jobs' declared CPUs.

## What Changes

The original host config rules below are historical: [derive-tests-pool](../derive-tests-pool/proposal.md)
supersedes them. The current host config contract lives in that change's spec delta. #1553 also
supersedes mode-specific Compose and display behavior below: see this change's updated spec deltas.

- A host config table `[pools.tests]` with `cpus` (exactly the `general` ids) and `mode`: `shares` (the default) or `limit`. Without it nothing changes.
- With a pool, a container job is admitted without CPU ids: it holds a share of the pool, and the sum of the declared CPUs of the running shares stays at or under the pool's size. Memory is counted as before.
- The compose override of such a job gives every service the pool as its `cpuset` and, in `shares` mode, `cpu_shares` of 256 a declared CPU with no quota; in `limit` mode a `cpus` quota and no weight.
- The weight and the quota are per container (Compose has no per-project value): a sidecar adds to a job's `limit` quota. Admission counts the declared CPUs once.
- With a pool nothing is lent either way: a TLA or Quint job never takes a pool CPU, a container job never takes a TLA-affined one.
- The page and `wrq status` show a pool job's CPU limit or its share of the pool, depending on its admitted mode, and the Hosts page shows the pool as one block with the declared and overbooked CPUs and its jobs.
- A config whose pool holds a TLA-affined CPU, is empty or is not the `general` ids is refused.

## Capabilities

### Modified Capabilities

- `ledger`: admission into the pool, and no lending with a pool.
- `compose-override`: the pool cpuset and the weight or quota.
- `coordinator-api`: `pool_size` in a job record and `tests_pool` in a host record.
- `web-queue`: the pool as one block, and a pool job's CPU allocation in its slot.
- `client`: `pool limit N CPUs` in `limit` mode or `pool weight N of M` in `shares` mode in `wrq status`.

## Impact

`wrq-core` (`HostConfig`, `Ledger`, `Admission`, `compose_override`), `wrq-runner` (`RunRequest`), `wrq-coordinator` (`start_job`), the fake Docker (`CpuShares`), `examples/job-host/host.toml`. `Admission` gains the optional `pool`; no protocol bump, a stored ledger without it reads as pinned. `Admitted` gains the optional `pool_size`. The docs follow in the last Round of #416.
