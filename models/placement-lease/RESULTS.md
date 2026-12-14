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
| `model-placement-lease-quint` | passes | 555712 | 27431552 | 49 | 126 s | `60cd45ab60ac` |

<!-- models-results sha256: 459583d28beaee20017d7e56a5dec80f97b217882000bab74897ff1f8afcd562 9b5461e9fcbd27f962c1493de81c017a70349d83dac543d37fb24262c3a01b8d 60cd45ab60acaaf574540264dc1af9dd0aad2e7ee939f9969538d4649b417ad5 -->
