# Ledger ownership and restart orphan reaping

Bounded protocol model of the ownership invariant between per-host ledger
reservations (`running` and `frozen`) and coordinator state (`state.jobs`,
`peer_executor.placeholders`, `pool.retired_placements`, and `pool` queue
metadata), together with `forget_ended_beyond` pruning and restart orphan
reaping (`reap_orphaned_pool_entries` / `reap_orphaned_ledger_entries`).

Models two hosts (`1`, `2`), two jobs (`j1`, `j2`), one steal placeholder
(`steal`), and one retired placement (`lost`), including crash/leak faults that
leave orphaned reservations on a host ledger before coordinator restart.

| Invariant | Checked contract |
| --- | --- |
| `inv_forget_never_orphans` | `forget_ended_beyond` never prunes an ended job that still holds a `running` or `frozen` ledger entry on any host. |
| `inv_reconciled_ownership` | After `restartReap`, every active (`running` or `frozen`) ledger entry on every host has a live owner on that host (a `Running`/`Stopping` job, an `Ended` job with `host_lost_cpu_hold` or `retains_lost_load_hold`, a live `steal:` placeholder, or a live `!lost:` retired placement). |
| `inv_live_owners_preserved` | `restartReap` never drops a reservation belonging to a live owner on that host. |
| `inv_queue_metadata_preserved` | `restartReap` never strips `pool` queue metadata (`fifo`/`critical`/`pending_starts`) from a `Queued` job or from an entry live on another host. |

## Rust counterpart mapping

| Quint action or rule | Rust counterpart |
| --- | --- |
| `jobHoldsOn` | `State::job_holds_running_reservation` (`crates/wrq-coordinator/src/core/model.rs`) |
| `isLiveOn` | `State::pool_reservation_is_live` (`crates/wrq-coordinator/src/core/model.rs`) |
| `forgetEnded` | `State::forget_ended_beyond` (`crates/wrq-coordinator/src/core/model.rs`) |
| `observeMissingAttempt` | `proves_absence` + `Coordinator::observed` (`crates/wrq-coordinator/src/cluster/pool_service.rs`, `coordinator.rs`) |
| `restartReap` | `State::reap_orphaned_pool_entries` / `State::reap_orphaned_ledger_entries` (`crates/wrq-coordinator/src/core/model.rs`, called before CPU-layout validation in `pool_config.rs` and `coordinator.rs`) |

Run `just models-check` for typechecking, fixed-seed simulation, and six
directed traces (`quint test models/ledger-ownership/ledger-ownership.qnt --backend=typescript`).
