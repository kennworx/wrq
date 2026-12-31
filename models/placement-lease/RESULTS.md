# placement-lease

[How to read the table](../README.md#reading-a-results-table).

2026-12-08. TLC checks `inv_safety` with at most one peer attempt, an idle
local runner and aligned clocks. The local runner cannot prepare, execute, crash,
or partition. Without retries, the peer cannot receive a second attempt. This row
therefore does not check exclusive execution across the two runners or local retry
after peer loss: `inv_exclusive` and `inv_local_retry_after_peer` hold vacuously.
The directed traces exercise retry and clock skew. The one configuration ended as
headed.

| Configuration | Outcome | Distinct states | Generated | Depth | Time | Job |
| --- | --- | --- | --- | --- | --- | --- |
| `model-placement-lease-quint` | passes | 555712 | 27431552 | 49 | 18 s | `9331eba653d3` |

<!-- models-results sha256: 83fd817596727df589317f8166cee6eca05130506be6ac4ace1573cc5eb800a2 63ddba82f609c7fd38853841935fbaf90b9ad328e2e2dcd64e72fc671b40b397 9331eba653d3df81b1e806cc8784a78b4e45f815a01041a99a0227ce0e19aa4f -->
