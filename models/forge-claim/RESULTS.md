# forge-claim

[How to read the table](../README.md#reading-a-results-table).

2026-12-08. The generated row below uses TLC to check `inv_safety` in all four claim modes with one handle. The directed traces still cover the second arrival. The one declared configuration ended as headed.

The earlier two-handle configuration also passed after resuming. The generated count is TLC's final figure after checkpoint recovery; time includes the earlier attempts.

| Earlier configuration | Outcome | Distinct states | Generated | Depth | Time | Job |
| --- | --- | --- | --- | --- | --- | --- |
| Two handles | passes | 122073088 | 1457853883 | 52 | 3457 s | `dd2a01e4e3fb` |

| Configuration | Outcome | Distinct states | Generated | Depth | Time | Job |
| --- | --- | --- | --- | --- | --- | --- |
| `model-forge-claim-quint` | passes | 1336320 | 47480324 | 35 | 8 s | `96cf8a7ad18f` |

<!-- models-results sha256: 2cc9b6979413119c25567475e27850ecff4caed63492775c3515225063e5a55f d8354739e1d21e6439823d63e5fb79dd788c7d28e397324ae9823622a89480ac 96cf8a7ad18fa72fbe3f97750a7aefbf5cfccd899d7401273a04f6b05515c8f4 -->
