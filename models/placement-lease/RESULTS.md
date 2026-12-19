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
| `model-placement-lease-quint` | passes | 555712 | 27431552 | 49 | 20 s | `ec570f7a196c` |

<!-- models-results sha256: 7c24eb2f617d6f40ad2783b6d96584de0cb7e65f3fa0e5a4b84f674e14a8ca23 c8a7108d7218ab482c85d62845fc493b3de619f664593a9b128ca357df75cd09 ec570f7a196cb877767bc7781f6771025b8a709c7fa9a6e280d72b3147fee86c -->
