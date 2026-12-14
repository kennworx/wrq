## Why

The runner's stop left no trace on the jobs it left running, so after a host stop (which takes the job containers too) the next start settled them as `host restarted` or as a lost container, and the stop waited for its in-flight calls without a limit. #270 (case A of #269) makes a stop bounded and truthful.

## What Changes

- On SIGTERM the combined service stops placing work, waits at most 100 seconds for its in-flight calls, records on every running attempt that the runner stopped (a durable marker), saves the ledger, removes its socket and exits 0. The jobs' containers are siblings and keep running, as before.
- At the next start, an attempt with the marker whose containers survived is adopted and the marker is cleared. An attempt with the marker whose containers are gone (a host stop) ends `error: interrupted by a runner stop` (exit code 70), with its logs kept. A TLA or Quint job with a complete checkpoint becomes paused with that reason, as a job found gone after a host restart is.
- An attempt without the marker is settled as before (`host restarted`, a lost container): that is #271's.
- A stale `coordinator.lock` or `coordinator.sock` left by a killed service never blocks the next start, and the ledger opens after a kill (pinned by tests; the behaviour already held).
- The runner's `StopTimeout=300` (from #273) is longer than the 100-second drain.

## Capabilities

### Modified Capabilities

- `runner-deployment`: the stop drains, marks running jobs, and exits 0.

## Impact

`wrq-runner` (`Runner::note_runner_stop`, `decide`), `wrq-coordinator` (`drain`, `service`), `docs/pve-operator.md`, the glossary. The serve-pool coordinator and the separate `serve_runner` are unchanged.
