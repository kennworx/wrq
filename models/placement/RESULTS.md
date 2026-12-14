# placement

[How to read the table](../README.md#reading-a-results-table).

2026-12-17. Checked `inv_safety` on the sans-IO multi-user, multi-machine placement model (per-kind host scoring, skip-ahead, single-host memory reservations, owner host restriction, and owner CPU cap) with tlx from the `martynovs/tlx` fork pin (`c1dbf675`). The one configuration ended as headed.

| Configuration | Outcome | Distinct states | Generated | Depth | Time | Job |
| --- | --- | --- | --- | --- | --- | --- |
| `model-placement` | passes | 24056 | 114199 | 10 | 28 s | `5834bc007511` |

<!-- models-results sha256: 42777c7386dd6243c8b059f4cf68580f202162df7f7f8844ab382163d9170eb3 9c244ca6d3c0f42be06bdded0dc27e7d9bb00b1f7ec1c041734d7615dde160f7 5834bc0075110852c1cb23f970b2aaf054002d13b0a5e0890e2ca3afc96a3836 -->
