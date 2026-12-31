# ledger-ownership

[How to read the table](../README.md#reading-a-results-table).

2026-12-24. Checks `inv_safety` across host ledger reservations (`running` and `frozen`), job lifecycle, `forget_ended_beyond` pruning, confirmed missing-attempt recovery, synthetic `steal:`/`!lost:` entries, and restart orphan reaping with `tlx`. The one configuration ended as headed.

| Configuration | Outcome | Distinct states | Generated | Depth | Time | Job |
| --- | --- | --- | --- | --- | --- | --- |
| `model-ledger-ownership` | passes | 1440000 | 345984001 | 21 | 76 s | `86df3234fc4d` |

<!-- models-results sha256: c5e0aa818ba45d38d417f4787f0500067d4953a101eaa6d1a0ac8713eaf3232d 753aca7bfe6af8b20ff0896b8d18b8f2bdff0f5686835550304a6cb3c3e8817a 86df3234fc4d0d6bf7606b3977dbead6a1bce54f1a5a20e27eedbed75820c55b -->
