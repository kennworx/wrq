# peer-steal

[How to read the table](../README.md#reading-a-results-table).

2026-12-19. Checks `inv_safety` across owner-pushed `queue_sync`, staleness expiry, steal placeholder lifecycle, claim races, local-start races, connectivity loss timeout with per-peer failure cap, healthy-peer re-steal, reconnect reconciliation (`complete` accept/reject), and site restarts with `tlx`. The one configuration ended as headed.

| Configuration | Outcome | Distinct states | Generated | Depth | Time | Job |
| --- | --- | --- | --- | --- | --- | --- |
| `model-peer-steal` | passes | 14976384 | 175868577 | 56 | 15 s | `dfb057d3cd63` |

<!-- models-results sha256: 5ed56a2eab3e1ac28624a1a4f9af3550db557d6835b21e3aeebdf87014d1430b 7dfca154697ae917e1abfde67bf5486bf91da5714a4367a1361aae3b7060d75b dfb057d3cd63b4a16cf4b8509ce1829cb404ee1bad3b72cba4d0a1b1fdd6d559 -->
