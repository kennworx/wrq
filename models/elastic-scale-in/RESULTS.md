# elastic-scale-in

[How to read the table](../README.md#reading-a-results-table).

2026-12-19. Checks `inv_safety` across elastic host boot, enrollment, placement racing drain, drain cancellation, removable gating (zero active attempts, zero unsettled placements, zero pinned checkpoints), preemption, and deletion with `tlx`. The one configuration ended as headed.

| Configuration | Outcome | Distinct states | Generated | Depth | Time | Job |
| --- | --- | --- | --- | --- | --- | --- |
| `model-elastic-scale-in` | passes | 90 | 364 | 12 | 10 s | `e09529b44b17` |

<!-- models-results sha256: 9f65ff9bf5f6fcec8536e28a7d707dd646acfd26cd7455bc7932dc59174fb202 929f24a300191327e2da10af02222b7a84ddb609926ef6eeff31db7e46550aad e09529b44b174a90665949a6de78aa071d634842c2062eeca4490bdf4d67379c -->
