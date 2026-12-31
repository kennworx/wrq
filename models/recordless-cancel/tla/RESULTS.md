# recordless-cancel (TLA+ liveness twin)

[How to read the table](../../README.md#reading-a-results-table).

2026-12-28. TLA+ liveness twin for `models/recordless-cancel/recordless-cancel.qnt`, discovered via `tla-model-improve`. Checks `InvSafety` and TLC temporal liveness `LiveRelease` (`[]((mgrPhase = "Stopping" \/ hostLostHold) => <>(~LedgerHeld))`), reproduces the pre-fix `host_lost_cpu_hold` livelock (`RecordlessCancel_bug_host_lost.cfg`), and verifies reachability witnesses for both already-started recordless settlement and unstarted refusal guarding. All configurations ended as headed.

| Configuration | Outcome | Distinct states | Generated | Depth | Time | Job |
| --- | --- | --- | --- | --- | --- | --- |
| `RecordlessCancel.cfg` | passes | 24 | 48 | 6 | 1 s | `32bb8ff1b41e` |
| `RecordlessCancel_bug_host_lost.cfg` | fails as headed (`LiveRelease`) | 24 | 48 | 6 | 1 s | `5f427dd69945` |
| `RecordlessCancel_reach_host_lost.cfg` | fails as headed (`NeverHostLostRecordlessSettled`) | 24 | 47 | 6 | 1 s | `f54735c409f5` |
| `RecordlessCancel_reach_unstarted_guarded.cfg` | fails as headed (`NeverUnstartedGuarded`) | 22 | 43 | 5 | 1 s | `b5cc6c867682` |

<!-- models-results sha256: 947b88fdae73a6c0fc1a0548371454d6494e02d3f9470bb9610d6b92aa4946c3 b1af5b80b3773fcc2b35cd1fbc68aca736a8eb69e34af985570250694172bd2c 32bb8ff1b41e7363f857a9f463ebaba884a1fe9c204f02aee10cafe8b16340ba 5f427dd6994590b1e147f1569abeebac8ce535e48cedc1323ff6500a66374213 f54735c409f598009ebe8205f56468c8ad5cafb75fe7b8ef9a8d4aa700dd2342 b5cc6c8676824b0522a167993a025ec806ba87d7df67bd7a89f025607d3fd267 -->
