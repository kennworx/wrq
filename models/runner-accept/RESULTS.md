# runner-accept

[How to read the table](../README.md#reading-a-results-table).

2026-12-27. Checks `inv_safety` across burst arrivals, bounded concurrency (`LIMIT = 3`), backpressure deferral, immediate listener close on stop, in-flight drain, and socket removal with `tlx`. The one configuration ended as headed.

| Configuration | Outcome | Distinct states | Generated | Depth | Time | Job |
| --- | --- | --- | --- | --- | --- | --- |
| `model-runner-accept` | passes | 78 | 358 | 8 | 4 s | `e31fb5a9ff25` |

<!-- models-results sha256: 7feb74933191f50afed282b6acefe1b70e7dcea05b5cdafea4c838e463dfcec1 e2ec488bc70a55402a0714f72d0dee7d971777f222d75c329d28d407da4504a8 e31fb5a9ff255c7430f071ef9b7631fd49fbe2814bcc7e5b270ffdc0ebe268b8 -->
