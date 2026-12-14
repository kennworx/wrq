## Why

On a host with thousands of images, an inherited `wrq.component=ci-image` made every derivative look pinned. The sweep removed nothing even when job builds had already lost their tags (#1755).

## What Changes

- Keep IDs from exact configured and current references, runner version retention, queued build keys, active claims and container use.
- Keep and report managed dangling IDs without trusted provenance. The existing operator-acknowledged cleanup still protects inherited `wrq.component=ci-image` IDs even when they are dangling. Safe cleanup of that backlog remains outstanding in #1755.
- Bound each scheduled deletion pass, and report keep reasons, the dangling count and consecutive over-limit passes with no progress.

## Impact

Runner image retention and its existing status report. No config key, end-of-run policy, base-image last-use tracking or per-project reporting changes.
