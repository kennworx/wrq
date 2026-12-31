# placement

[How to read the table](../README.md#reading-a-results-table).

2026-12-17. Checked `inv_safety` on the sans-IO multi-user, multi-machine placement model (per-kind host scoring, skip-ahead, single-host memory reservations, owner host restriction, and owner CPU cap) with tlx from the `martynovs/tlx` fork pin (`c1dbf675`). The one configuration ended as headed.

| Configuration | Outcome | Distinct states | Generated | Depth | Time | Job |
| --- | --- | --- | --- | --- | --- | --- |
| `model-placement` | passes | 24056 | 114199 | 10 | 22 s | `df8f1b69c79d` |

<!-- models-results sha256: 4f13d396166ec1f1f80e61a501b31e389814b08f053c5b8fccd1caec1bcc40f4 d922aae81ffbf4cf4c59261fb8f38f2483c6cb42a45ab6f9a34010c090494c4e df8f1b69c79d3a473f0ae55379ff2e8f3a36d83010a84d4b77df7330968baccb -->
