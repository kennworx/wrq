# recordless-cancel

[How to read the table](../README.md#reading-a-results-table).

2026-12-28. Checks `inv_safety` across record loss (`Missing`), record corruption (`Corrupt`), read-only `runner-poll`, per-attempt start lock serialization, transient teardown failure/retry, persistent volume preservation, and foreign container isolation with `tlx`. The one configuration ended as headed.

| Configuration | Outcome | Distinct states | Generated | Depth | Time | Job |
| --- | --- | --- | --- | --- | --- | --- |
| `model-recordless-cancel` | passes | 19 | 94 | 4 | 4 s | `393dc91f8197` |

<!-- models-results sha256: 29cb33d1bf47becdba47380dc99a2549c08fbd032774d25b73a09e2a8ea78d0c c58f8a5c8c14483b2caa734ac871678aa175da82b9cc4fb9457dc640238f3cd0 393dc91f8197f49350f437bf11a65b83adf0d2f4d387dcfb7ec7559a37b22e08 -->
