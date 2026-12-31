# GitLab registration

[How to read the table](../README.md#reading-a-results-table).

2026-12-31. Two admitted calls share a registration key or use independent keys.
The safety check covers up to two runner IDs and three token generations per ID,
including lost replies, process restarts, invalid credentials and failed file replacement.
It assumes earlier requests have finished and their effects are visible when the
manager lists project runners. The recovery witness requires both calls to return
the same recovered token. The late-POST witness drops the first assumption: a
timed-out create can finish after an empty list and leave two matching runners.
The directed traces also check refusal of an ambiguous list. Neither the file
lock nor a unique description makes GitLab's create request idempotent.
All three configurations ended as headed.

| Configuration | Outcome | Distinct states | Generated | Depth | Time | Job |
| --- | --- | --- | --- | --- | --- | --- |
| `model-gitlab-registration` | passes | 326327 | 2042584 | 44 | 5 s | `a98b0d406bc3` |
| `model-gitlab-registration-late-duplicate` | witness `late_duplicate` reached in 7 steps ([raw trace](https://wrq.example.test/api/v1/jobs/6e540e57b8cb2123275556bf3af1e243dbe8af4cd9db2110bf1275b0cc315ff8/log/raw)) | 475 | 1297 | 9 | 5 s | `6e540e57b8cb` |
| `model-gitlab-registration-recovered-reuse` | witness `recovered_reuse` reached in 14 steps ([raw trace](https://wrq.example.test/api/v1/jobs/57186bb1c39683bbe37e82351051883950d9c8675e9e9fa9352c21c49eafc2f5/log/raw)) | 9061 | 36596 | 15 | 5 s | `57186bb1c396` |

<!-- models-results sha256: 3f27791b7ce2945c547d635318c251ed88c86f5ba7d59ea337f04052737be5b1 6089f50214c886ab63439e9fcde99004eeed3645ac8d43af14c2fa128744346a a98b0d406bc367edf85b72b86cb515e595644fd0a4526d96a02f908584b63c35 6e540e57b8cb2123275556bf3af1e243dbe8af4cd9db2110bf1275b0cc315ff8 57186bb1c39683bbe37e82351051883950d9c8675e9e9fa9352c21c49eafc2f5 -->
