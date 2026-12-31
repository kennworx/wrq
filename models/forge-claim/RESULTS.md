# forge-claim

[How to read the table](../README.md#reading-a-results-table).

2026-12-08. The generated row below uses TLC to check `inv_safety` in all four claim modes with one handle. The directed traces still cover the second arrival. The one declared configuration ended as headed.

The earlier two-handle configuration also passed after resuming. The generated count is TLC's final figure after checkpoint recovery; time includes the earlier attempts.

| Earlier configuration | Outcome | Distinct states | Generated | Depth | Time | Job |
| --- | --- | --- | --- | --- | --- | --- |
| Two handles | passes | 122073088 | 1457853883 | 52 | 3457 s | `dd2a01e4e3fb` |

| Configuration | Outcome | Distinct states | Generated | Depth | Time | Job |
| --- | --- | --- | --- | --- | --- | --- |
| `model-forge-claim-quint` | passes | 1336320 | 47480324 | 35 | 8 s | `f6ffb17254f0` |

<!-- models-results sha256: a54fda7679231e5669e198a06a703c9ed8f7aa9f60ecd2d0776da7b193039a6f bee5aabba0aadf7383b346bd16bc41c07ec143d2c78a8b5f97fb0c7acf8a6ca2 f6ffb17254f0ed9a3d283eba5f98807d0d45fb3832d94c3aaa93f22d14ac66eb -->
