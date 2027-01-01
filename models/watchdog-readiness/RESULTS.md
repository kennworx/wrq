# watchdog-readiness

[How to read the table](../README.md#reading-a-results-table).

2027-01-01. `inv_safety` checks one runner, one watchdog at a time, one
leased attempt, two distinct engine roots and ticks 0–3 (deadline 1, renewal
2). Creating `placement-expiry` on an empty replacement does not authorize
work. The watchdog needs a provisioned `runner-id` and the runner rejects
a locked marker for another instance, even on the same engine. The model
assumes the operator provisions a new host once and restores the entire
original directory after a storage fault, never just the ID. It swaps
volumes between service runs. Image pinning remains an operator policy.

The [model](watchdog-readiness.qnt) follows
[`ready_engine`, grant installation and expiry](../../crates/wrq-runner/src/core/placement_expiry.rs#L92)
and [the separate Compose start](../../crates/wrq-runner/src/core/runner/placement.rs#L215).
An unlocked or replaced inode cannot pass a pending probe. Losing the watchdog
after the second lock check does not revoke a returned result or stop running
containers. A delayed start can beat removal but cannot recreate removed
containers. The model checks the locked deadline reread, sealing and fresh
same-engine absence before recording proof. It assumes trusted durable storage,
working locks and accurate engine listings. It does not check image compatibility,
settlement grants, eventual recovery or the five-second stop bound.
The [TLC checks](tla/RESULTS.md) cover progress after an operator restores the original volume.

| Configuration | Outcome | Distinct states | Generated | Depth | Time | Job |
| --- | --- | --- | --- | --- | --- | --- |
| `model-watchdog-readiness` | passes | 19196 | 118083 | 39 | 4 s | `44ab6b8efe66` |

<!-- models-results sha256: d40d56cd30ec465c4bccbcc6ae6b4e8b35f3b3de47429e10bce45219d84225d6 6dc348567aeca3f2517c7595b578fde351500ad96f189fa7a5cef66faecf73b0 44ab6b8efe66de65bdf79ea5102923318734cd3608a0db52d4a0e682800e4cdd -->
