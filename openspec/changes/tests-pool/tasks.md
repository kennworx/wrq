## 1. Pool config, admission and the compose override

- [x] `[pools.tests]` in the host config: `cpus` and `mode`, refused when empty, overlapping the TLA CPUs or not the `general` ids.
- [x] The ledger admits a container job into the pool at most the pool's size in declared CPUs, with no ids, and lends nothing either way.
- [x] The compose override carries the pool cpuset and the weight (`shares`) or the quota (`limit`).
- [x] The runner starts a pooled job; the fake Docker records `CpuShares`.
- [x] `examples/pve/host.toml` enables the pool.

## 2. The page and `wrq status`

- [x] A job record has `pool_size` and a host record `tests_pool`.
- [x] `wrq status` and `wrq ls` show `pool limit N CPUs` in `limit` mode or `pool weight N of M` in `shares` mode; the MCP tools carry the two original pool fields.
- [x] The Hosts page shows the pool as one block with its jobs; Running and Ended rows show the job's CPU allocation in the slot.

## 3. The Docker e2e and `docs/pve-operator.md`

- [x] A Docker e2e on a local Docker, `#[ignore]`d and outside the gate: weights 1:3 on a busy pool get about 1:3 of the CPU, a pinned job keeps its id, `limit` mode writes a quota and no weight.
- [x] `docs/pve-operator.md`: the tests pool, its two modes, how to read the page; `cpu_ids` is for TLA and Quint.
- [x] A pool job and a pool block on the Hosts page in `just/lib/shots.js`.
