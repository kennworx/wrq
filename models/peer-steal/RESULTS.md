# peer-steal

[How to read the table](../README.md#reading-a-results-table).

2026-12-19. Checks `inv_safety` across owner-pushed `queue_sync`, staleness expiry, steal placeholder lifecycle, claim races, local-start races, connectivity loss timeout with per-peer failure cap, healthy-peer re-steal, reconnect reconciliation (`complete` accept/reject), and site restarts with `tlx`. The one configuration ended as headed.

| Configuration | Outcome | Distinct states | Generated | Depth | Time | Job |
| --- | --- | --- | --- | --- | --- | --- |
| `model-peer-steal` | passes | 14976384 | 175868577 | 56 | 10 s | `a105f6ef4298` |

<!-- models-results sha256: ba45bdb6c9804be25c222e8e302ae89360d666077076aa604a7029ed756eaedf bf45d94a35eec742d6f1c9f5c98246ce3a4dd54787a3acd97b37727836621603 a105f6ef429802a500caa0296d76a226584833928fc42668042217b6a5594f2d -->
