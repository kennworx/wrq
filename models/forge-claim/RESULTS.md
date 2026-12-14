# forge-claim

[How to read the table](../README.md#reading-a-results-table).

2026-12-08. The generated row below uses TLC to check `inv_safety` in all four claim modes with one handle. The directed traces still cover the second arrival. The one declared configuration ended as headed.

The earlier two-handle configuration also passed after resuming. The generated count is TLC's final figure after checkpoint recovery; time includes the earlier attempts.

| Earlier configuration | Outcome | Distinct states | Generated | Depth | Time | Job |
| --- | --- | --- | --- | --- | --- | --- |
| Two handles | passes | 122073088 | 1457853883 | 52 | 3457 s | `dd2a01e4e3fb` |

| Configuration | Outcome | Distinct states | Generated | Depth | Time | Job |
| --- | --- | --- | --- | --- | --- | --- |
| `model-forge-claim-quint` | passes | 1336320 | 47480324 | 35 | 53 s | `9cc9f1d12ee0` |

<!-- models-results sha256: d8b4ae23594b6844cec5ad25da7f1085d544040e8349acccdf762b445fe85b48 b40e38c66969c9baf51b7551dfa2af92dd315542bdf24e44396d02b80a76a6bf 9cc9f1d12ee0f0abc69f84f02c1c023b9642d4a7dfd736fff57e5c1c2e22142a -->
