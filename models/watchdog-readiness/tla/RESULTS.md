# Watchdog recovery

[How to read the table](../../README.md#reading-a-results-table).

2027-01-01. TLC checks one outstanding lease, one storage disruption, one
watchdog crash and one transient failure. With no further renewal, fair scans
and eventual operator repair, the watchdog must record verified absence.
Repair restores the original durable record, engine and executable and
restarts the service. This does not establish a time bound or recovery after
permanent loss of the record.

Only the original volume can pass readiness. The witnesses reach an empty
directory with a running scanner but no lock, a foreign binding rejected
despite a lock, a crash after removal but before durable proof, and recovery
after all three faults. The [Quint model](../watchdog-readiness.qnt) checks
the two lock probes, runner identity and engine comparison separately.

| Configuration | Outcome | Distinct states | Generated | Depth | Time | Job |
| --- | --- | --- | --- | --- | --- | --- |
| `WatchdogRecovery.cfg` | passes | 564 | 1689 | 14 | 1 s | `a791bbaa677b` |
| `WatchdogRecovery_reach_blind.cfg` | fails as headed (`NeverBlind`) | 144 | 336 | 7 | 1 s | `43730d0b1e66` |
| `WatchdogRecovery_reach_foreign.cfg` | fails as headed (`NeverForeign`) | 368 | 847 | 13 | 1 s | `b4246b229e90` |
| `WatchdogRecovery_reach_interrupted.cfg` | fails as headed (`NeverInterrupted`) | 395 | 1021 | 10 | 1 s | `c0e74e734435` |
| `WatchdogRecovery_reach_recovered.cfg` | fails as headed (`NeverRecovered`) | 564 | 1688 | 14 | 1 s | `eb69f863928e` |

<!-- models-results sha256: 4354d4319326d97d6c910969ef226be08a735e0b8293e5ed8d1415cff16f8693 e15e9a5bcb89e513fbaea6f37100a2bf65560874bb1bf40c518b62bf1bf41225 a791bbaa677b13e598ec65b95e2d7b2ba30ed36c184c9c9d28ce9fbc8c70c1c6 43730d0b1e6629fa2092725fed8bd9c26ba062f5cc749d982504e66f63666e39 b4246b229e90280b48044fd030864708d7f90b3827fdea848d19156f08d4e4f4 c0e74e734435b9c747ea79149d4a263cff8071878e7a7ea85b4368db89e8397b eb69f863928ea8d4f3c8fda5954f3c6c2cd9e0711dd2ee58fc04292cfce3015e -->
