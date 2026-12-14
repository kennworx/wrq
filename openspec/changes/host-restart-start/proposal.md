## Why

#271 (case B of #269): after a host restart the runner starts from a ledger that shows running jobs whose containers are gone, and no stop marker was written (the host or the runner was killed). A changed boot id already ended such a job `host restarted`, but a job whose containers were gone with the same boot id (a killed runner on a restarted Docker daemon, removed containers) ended `attempt container missing or start interrupted`, and a model check with a complete checkpoint ended `error` instead of paused. Neither reason named the restart.

## What Changes

- Every running job is reconciled against Docker by label (`wrq.job`) as before. A job with no container, no stop marker and a completed start ends `error: interrupted by a host restart` (exit code 70, logs kept); the changed boot id gives the same reason (it was `host restarted`).
- A TLA or Quint job with a complete checkpoint becomes paused for both causes, so `wrq tla resume` continues it.
- A start that was cut off (the containers never existed) keeps its own reason.
- Queued jobs stay queued and run in order once the lost jobs' CPUs and memory are returned.

## Capabilities

### Modified Capabilities

- `container-runner`: the recovery requirement names the restart.

## Impact

`wrq-runner` (`decide`, `complete`), the glossary and operator guide. No new reconcile path: this is #154's and #270's.
