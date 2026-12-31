# elastic-scale-in

[How to read the table](../README.md#reading-a-results-table).

2026-12-19. Checks `inv_safety` across elastic host boot, enrollment, placement racing drain, drain cancellation, removable gating (zero active attempts, zero unsettled placements, zero pinned checkpoints), preemption, and deletion with `tlx`. The one configuration ended as headed.

| Configuration | Outcome | Distinct states | Generated | Depth | Time | Job |
| --- | --- | --- | --- | --- | --- | --- |
| `model-elastic-scale-in` | passes | 90 | 364 | 12 | 4 s | `cfde691c6b64` |

<!-- models-results sha256: 07dd09907f1c999361123c0d00285fb2058924a655e21d195f7e765a26d2526b 140558f112d61c7b995233643ac9adf39223637c32786c38dde2d100efb4507c cfde691c6b648593f57604b7f2746fbac9061127606ad214ac268f9182654797 -->
