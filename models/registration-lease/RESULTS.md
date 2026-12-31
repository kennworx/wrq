# GitHub and Gitea registration leases

[How to read the table](../README.md#reading-a-results-table).

2026-12-31. Two admitted attempts contend for the same key or acquire independent
keys. The safety check covers up to two prior identities and two fresh names,
including validation, delayed replies, failed writes and process crashes. Release
requires a proven non-start or a cleaned, ended attempt with an exact terminal
claim. The witnesses exercise a crash between pool and receipt writes, a late
registration after timeout, replacement of a deleted identity, and replay of an
old settlement after the same registration has been lent again. A lost reply
can leave an orphan at the forge, and undetectable credential revocation can
leave a lease held indefinitely. The model checks safety, not eventual reuse.
The safety check passed and all four witnesses were reached.

| Configuration | Outcome | Distinct states | Generated | Depth | Time | Job |
| --- | --- | --- | --- | --- | --- | --- |
| `model-registration-lease` | passes | 109170 | 432056 | 37 | 4 s | `31e22a28da0b` |
| `model-registration-lease-crash` | witness `crash` reached in 13 steps ([raw trace](https://wrq.example.test/api/v1/jobs/0e906c167eb91a842d3e0407584856f4f2cd044a0aa0056cd763e57c75c09256/log/raw)) | 1241 | 2721 | 14 | 4 s | `0e906c167eb9` |
| `model-registration-lease-late` | witness `late` reached in 13 steps ([raw trace](https://wrq.example.test/api/v1/jobs/8429d1cfd5d1b8a03ce286e1297014b503732e8a117f73fcbd31046a061a1ebb/log/raw)) | 407 | 958 | 18 | 5 s | `8429d1cfd5d1` |
| `model-registration-lease-rotation` | witness `rotation` reached in 11 steps ([raw trace](https://wrq.example.test/api/v1/jobs/10397a842cb43e2cec6b374bb34822cd979aa190a3ca074ccf65cb7427581521/log/raw)) | 957 | 2021 | 13 | 4 s | `10397a842cb4` |
| `model-registration-lease-stale` | witness `stale` reached in 19 steps ([raw trace](https://wrq.example.test/api/v1/jobs/b5985612f0cbe687f2d9e2c6fe9acce790ae525edfae64ff0b08ae85ac552ef0/log/raw)) | 4822 | 13449 | 21 | 5 s | `b5985612f0cb` |

<!-- models-results sha256: 397ba47503c61fb951f4cb287ce053ad3d4b9bf4a2e3a85bc648f1f6c771fbbf da1af172aa64f8dc041d92cfdbe0a54ceeb4b7f89594082215d9d0ee6986ee1d 31e22a28da0be658f9d68d19ba89f8064bf1dfa55a2811117d16e74cf088b7d3 0e906c167eb91a842d3e0407584856f4f2cd044a0aa0056cd763e57c75c09256 8429d1cfd5d1b8a03ce286e1297014b503732e8a117f73fcbd31046a061a1ebb 10397a842cb43e2cec6b374bb34822cd979aa190a3ca074ccf65cb7427581521 b5985612f0cbe687f2d9e2c6fe9acce790ae525edfae64ff0b08ae85ac552ef0 -->
