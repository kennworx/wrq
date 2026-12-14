# placement-lease/tla

[How to read the table](../../README.md#reading-a-results-table).

2026-12-08. For the checked instance, Grace drops from 6 to 3 ticks, Cap from
3 to 2, and SettleBound from 4 to 3. Lease stays at 3, RenewPeriod at 1 and
Drift at 1. Both runners, clock skew, renewal, retry, all actions, all eight
invariants, `Settlement` and `OneOutcome` remain. This does not cover behaviors
that need the longer take-back grace, renewal horizon or settlement window, and
it does not prove the production implementation. The twin models the prior offer protocol,
not Quint's prepare/authorize/launch protocol, and does not check `inv_preparation`.
The one gated configuration ended as headed.

The original bounds are retained in [the opt-in deep configuration](deep/PlacementLease.cfg),
submitted with `wrq submit -f models/placement-lease/tla/.wrq-deep.toml model-placement-lease-deep`.
Neither historical job below counts toward freshness. The checkpoint job
`4db84e36c5b8` was **not a pass**: it stopped first at its 15-minute cap, then at its
30-minute cap with 9,130,351 distinct states and 682,594 still queued. No
violation was found before that stop. A [recovered attempt](https://git.pve.local/sergey/wrq/pulls/1665#issuecomment-154327)
ended with TLC's `java.lang.RuntimeException` (checker exit 255), not a property
verdict.

A later cold start on `medium` (8 CPUs, 30 GiB), job `517c20c15bb0`, **passed**.
It used the same module and original bounds; the configuration differed only by a
comment. TLC checked the temporal properties and finished in 29 min 37 s: it
found 12,584,000 distinct states, generated 160,193,556, reached depth 42, and
left no states queued.

| Configuration | Outcome | Distinct states | Generated | Depth | Time | Job |
| --- | --- | --- | --- | --- | --- | --- |
| `PlacementLease.cfg` | passes | 4774976 | 60527348 | 36 | 1081 s | `90069516a038` |

<!-- models-results sha256: 608442def25f55e03215d22762d2ec406b669ccb423122ffcf4550ffbbe1a50a 08273a5be8eeef66894468aae38f9e6695aa709bd802cf616073c5321280cac2 90069516a03898f3e8758e2845960a36aa929bb94ec99afa99edaf9ecb6d4b87 -->
