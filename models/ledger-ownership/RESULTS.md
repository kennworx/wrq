# ledger-ownership

[How to read the table](../README.md#reading-a-results-table).

2026-12-24. Checks `inv_safety` across host ledger reservations (`running` and `frozen`), job lifecycle, `forget_ended_beyond` pruning, confirmed missing-attempt recovery, synthetic `steal:`/`!lost:` entries, and restart orphan reaping with `tlx`. The one configuration ended as headed.

| Configuration | Outcome | Distinct states | Generated | Depth | Time | Job |
| --- | --- | --- | --- | --- | --- | --- |
| `model-ledger-ownership` | passes | 1440000 | 345984001 | 21 | 96 s | `8686fcee9002` |

<!-- models-results sha256: f0fd642907f34b2bc81b5b03ca5a9ed73b063255b36c77147962c6c97ec8f075 477be53df722aaf21b3efb6b7d369fbeb3b4da6d9bda9ac04887ab0d2456f497 8686fcee9002ee612c7d750ba0f361c1ec9623df715e75770607455192fc3977 -->
