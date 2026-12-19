# Peer work stealing and queue sync

Bounded protocol model of multi-site peer work stealing, owner-pushed
`queue_sync`, staleness expiry, steal placeholders, per-peer failure caps,
connectivity loss timeout, and reconnect reconciliation.

Models one owner site, one stealable container job, and two allowlisted peer
sites (`1` and `2`). Each peer tracks its cached queue freshness, local-job-first
gating (`localWaiting`), higher-priority peer tier preemption (`highPrioPending`),
durable steal placeholder stage and reserved CPUs, lease countdown, and durable
pre-expiry retained result epoch.

| Invariant | Checked contract |
| --- | --- |
| `inv_one_outcome` | At most one settlement occurs; once `finished`, `settledBy` is non-zero and `settlementCount == 1`. |
| `inv_stale_view_excluded` | Disconnected peers never hold a fresh queue view, and no steal placeholder is reserved from a stale view. |
| `inv_per_peer_failure_cap` | Once a peer reaches `MAX_FAILURES` (`1`), it never holds an `offered` or `stolen` attempt for that job again; healthy peers and own hosts remain eligible. |
| `inv_local_job_priority` | No steal placeholder is reserved while a local job is waiting or a higher-priority fresh peer entry is pending. |
| `inv_late_result_accept_reject` | Reconnect `complete` pushes are accepted only when the job is still `queued` (matching the retained timed-out attempt) or `stolen` (matching the active attempt), and rejected once started locally, claimed by another peer, or settled. |
| `inv_single_claim_and_offer` | At most one peer holds an active `offered` or `stolen` attempt; unsolicited offers without a matching live placeholder claim are refused. |
| `inv_placeholder_capacity` | Live placeholders reserve exactly `JOB_CPUS` within `HOST_CPUS`; released or cleaned placeholders hold `0` CPUs. |

`just models-check` runs typechecking, fixed-seed simulation, and nine directed
traces (`quint test models/peer-steal/peer-steal.qnt --backend=typescript`);
`wrq submit model-peer-steal` runs the exhaustive `tlx` check.
