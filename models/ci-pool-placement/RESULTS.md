# ci-pool-placement

[How to read the table](../README.md#reading-a-results-table).

2026-12-27. Checks `inv_safety` across dynamic runner join (`pve3` without local `ca.crt` or secrets), manager-owned inline CA + registration delivery, runner-local engine socket translation, and unpinned CI job spreading across `pve1`/`pve2`/`pve3` with `tlx`. The one configuration ended as headed.

| Configuration | Outcome | Distinct states | Generated | Depth | Time | Job |
| --- | --- | --- | --- | --- | --- | --- |
| `model-ci-pool-placement` | passes | 51646 | 162102 | 11 | 26 s | `0cbdfbfb664a` |

<!-- models-results sha256: b9ce22090abfcf8d942dde3b3f99c82e3d3c8fbe138139364254b4a1f0e3ef50 01c4f8287c968a1eba60cefe43d86f4553277846582bd7c9217b7a3eac63a4fa 0cbdfbfb664a878fbef56bc70c7945483654ffa11f1209361a761e95d6a72781 -->
