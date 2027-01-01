# History refresh progress

[How to read the table](../../README.md#reading-a-results-table).

2027-01-01. TLC checks four jobs in ID order: an unreadable ledger row,
a missing runner record, a changed attempt and an expired log. The first
failure consumes a dispatch slot. The second record stays missing. The last
two either change in place or disappear in a storage rebuild. In the rebuild
case, each must be observed missing before its row returns at the same version
or its expiry marker appears. With one or two slots, both jobs must converge.
Full reads must stop for all three runner records while retain probes continue.

The timer continues, outstanding calls finish and enabled changes eventually
occur. One manager restart and one transient recovery failure are allowed.
There is no fairness assumption on individual job selection. The witnesses
reach a change overtaking a read and convergence after rebuild, restart and failure.
The [Quint model](../history-refresh.qnt) checks individual stamp decisions.

| Configuration | Outcome | Distinct states | Generated | Depth | Time | Job |
| --- | --- | --- | --- | --- | --- | --- |
| `HistoryRefresh.cfg` | passes | 4642 | 15568 | 23 | 1 s | `eb0fca32b328` |
| `HistoryRefresh_reach_late.cfg` | fails as headed (`NeverLate`) | 175 | 309 | 7 | 1 s | `47c57f79c5d3` |
| `HistoryRefresh_reach_recovery.cfg` | fails as headed (`NeverRecovered`) | 4316 | 14055 | 17 | 1 s | `b89efd2e9202` |
| `HistoryRefresh_single.cfg` | passes | 2237 | 6130 | 28 | 1 s | `f37dff75a00d` |

<!-- models-results sha256: 0014088f884c649a888bba65a19747e005c7dd7caffe801ddb83fbff5fe46c0d c0c591376acde523fa6e0d0f80009cfd2d1ba1f7afa891160bfe5adc0783a2c0 eb0fca32b3282405278afa0767e1707be3871e071ef0cacee501f8a40b6ff1af 47c57f79c5d36a2cd7a0018a3cdcdec92c75cb49ce3b774febff085223038fed b89efd2e92025ac0ac9c982a6a6bb73d4b86cf3b91cfc8683d6c0d7e353a6987 f37dff75a00d947c17da7601db3dada4fe47933d167cfe9caa43d03f45e5b2b7 -->
