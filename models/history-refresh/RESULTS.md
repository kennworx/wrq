# history-refresh

[How to read the table](../README.md#reading-a-results-table).

2027-01-01. `inv_safety` checks one attempt across writes, runner replacement,
storage loss and expiry. A confirmed miss keeps the local snapshot and stops
ordinary recovery, not probes or hold settlement. The directed traces cover
a row returning at the same version, expiry without a row, delayed replies
and transient failures. The job's outcome and checkpoint survive refresh.
The [TLC checks](tla/RESULTS.md) cover eventual refresh and rotation past
broken records.

| Configuration | Outcome | Distinct states | Generated | Depth | Time | Job |
| --- | --- | --- | --- | --- | --- | --- |
| `model-history-refresh` | passes | 7365 | 38563 | 23 | 4 s | `81a8207f5ae1` |

<!-- models-results sha256: 45a42b6ddaa49df20d29ffd35f7bc929c9cb3abe0f6892bb82987180a9ce6fb6 4a6e51ac7bf4b312062f195474d7f3d79cb80394ed8d03ed5de248b8e6e76848 81a8207f5ae1f06b577e08aa1bb9b9009c9c20922d573c8fd6d76bb330ae5fb7 -->
