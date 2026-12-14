## Why

The manager found by script over `/api/history` that container jobs declare 5 to 8 times the memory they use and that memory runs out before CPUs. The owner wants those numbers on a Stats page, always current (#306). This is its first step: the answer the page will read.

## What Changes

- `GET /api/stats` answers, computed on each read from the ended jobs the coordinator keeps, a row per job name (kind and name) and a row per size (`small`, `medium`, `big`, `container`): runs and their outcomes, declared against peak memory, declared CPUs and peak CPU use, running time against the size's time cap, and queue wait.
- It takes the filters `project`, `kind` and `outcome` and a `window` of `1h`, `24h`, `7d` or `all` (the default), counted from each job's end.
- Job records gain `cap_s`, the size's time cap in seconds (null for a container job).
- Nothing new is kept; history retention is unchanged. The host totals (CPU time used, time spent waiting for memory) need data that is not kept and are a later step.

## Capabilities

### Modified Capabilities

- `coordinator-api`: the `/api/stats` route.

## Impact

`wrq-coordinator` (`stats.rs`, `http.rs`, `http_views.rs`, `API.md`).
