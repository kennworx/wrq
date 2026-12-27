# runner-accept

[How to read the table](../README.md#reading-a-results-table).

2026-12-27. Checks `inv_safety` across burst arrivals, bounded concurrency (`LIMIT = 3`), backpressure deferral, immediate listener close on stop, in-flight drain, and socket removal with `tlx`. The one configuration ended as headed.

| Configuration | Outcome | Distinct states | Generated | Depth | Time | Job |
| --- | --- | --- | --- | --- | --- | --- |
| `model-runner-accept` | passes | 78 | 358 | 8 | 3 s | `1238306e19ac` |

<!-- models-results sha256: 7b5d6ee62dbdff826032ca7e5fa159e67a1f04b3ccac8bc5a1fa94f2c78aec62 2746552bc5ea36bfc49f2fff91195cd41598f90e8d2046e893516c53c72ddb2d 1238306e19acc4641efe3e3414d3905a242342289c559f87d8cea4c451a8710a -->
