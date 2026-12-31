# ci-pool-placement

[How to read the table](../README.md#reading-a-results-table).

2026-12-27. Checks `inv_safety` across dynamic runner join (`host3` without local `ca.crt` or secrets), manager-owned inline CA + registration delivery, runner-local engine socket translation, and unpinned CI job spreading across `host1`/`host2`/`host3` with `tlx`. The one configuration ended as headed.

| Configuration | Outcome | Distinct states | Generated | Depth | Time | Job |
| --- | --- | --- | --- | --- | --- | --- |
| `model-ci-pool-placement` | passes | 51646 | 162102 | 11 | 4 s | `b251311f50c6` |

<!-- models-results sha256: 65e25d141581f187c0e0e169f3d6cf235d2beeea7f5e74565182de60a40334ef de6caa5f11727644f0bbf545e25aa763f4c383b6edc4d9a6f8c5da7e14e0c5ed b251311f50c6764fa7255ebf7460d4377027627274722ec790e85591da1afe7b -->
