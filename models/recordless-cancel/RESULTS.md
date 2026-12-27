# recordless-cancel

[How to read the table](../README.md#reading-a-results-table).

2026-12-28. Checks `inv_safety` across record loss (`Missing`), record corruption (`Corrupt`), read-only `runner-poll`, per-attempt start lock serialization, transient teardown failure/retry, persistent volume preservation, and foreign container isolation with `tlx`. The one configuration ended as headed.

| Configuration | Outcome | Distinct states | Generated | Depth | Time | Job |
| --- | --- | --- | --- | --- | --- | --- |
| `model-recordless-cancel` | passes | 19 | 94 | 4 | 4 s | `b387edbb8306` |

<!-- models-results sha256: 1ff3455c4d6442209e0afdd4ecb02c16afbb35f3dc72d898f865e3e8a0cf8c6f dcd7e2db06f6fadf556019a3903aa03519fef23a61956e90a17eb50498ecf2eb b387edbb83062f18e99e5506de9e9ee66ab3e189341468bf663e0639250a5b50 -->
