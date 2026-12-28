# recordless-cancel (TLA+ liveness twin)

[How to read the table](../../README.md#reading-a-results-table).

2026-12-28. TLA+ liveness twin for `models/recordless-cancel/recordless-cancel.qnt`, discovered via `tla-model-improve`. Checks `InvSafety` and TLC temporal liveness `LiveRelease` (`[]((mgrPhase = "Stopping" \/ hostLostHold) => <>(~LedgerHeld))`), reproduces the pre-fix `host_lost_cpu_hold` livelock (`RecordlessCancel_bug_host_lost.cfg`), and verifies reachability witnesses for both already-started recordless settlement and unstarted refusal guarding. All configurations ended as headed.

| Configuration | Outcome | Distinct states | Generated | Depth | Time | Job |
| --- | --- | --- | --- | --- | --- | --- |
| `RecordlessCancel.cfg` | passes | 24 | 48 | 6 | 1 s | `68825b00fbcd` |
| `RecordlessCancel_bug_host_lost.cfg` | fails as headed (`LiveRelease`) | 24 | 48 | 6 | 1 s | `a3008e32e41c` |
| `RecordlessCancel_reach_host_lost.cfg` | fails as headed (`NeverHostLostRecordlessSettled`) | 24 | 47 | 6 | 1 s | `66645c851080` |
| `RecordlessCancel_reach_unstarted_guarded.cfg` | fails as headed (`NeverUnstartedGuarded`) | 22 | 43 | 5 | 1 s | `e111d7793664` |

<!-- models-results sha256: daa3d21c07cd3185d34cd11e59fb1894b0f5e77438c820e9aed2aa8beb243fe2 ad9908fbc3c29961f84ee5967b085b67a0860962f809bbbf0f147b950361de50 68825b00fbcd09766305d9a2298fd87641ca1fc60cedc0121c3045e4192de2fb a3008e32e41c53dd9ef743f8621b4ed329d1e131c371d74bcf3a0cb140510ee4 66645c8510807a706dec3a157245fe6bedff9728fbde46449520a65cc883ddbe e111d7793664a646b60d6b46a4dca3245c05a9346713e8f2c6de4d1b8081a4e7 -->
