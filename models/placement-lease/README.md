# Placement lease

`placement-lease.qnt` is the protocol model, not a description of current host
loss. It uses the proposed timings from its header. Run `just models-check` for
typechecking, bounded simulation, and seven directed traces: take-back after a
lost renewal and both restarts (including the early boundary and local-only
retry), cold preparation with lost replies and restarts, removal of an abandoned
preparation, refusal of a stale launch on the same runner and of a late settlement,
success after execution expiry, and
removal only after failed verification. To run
only those traces: `quint test models/placement-lease/placement-lease.qnt --backend=typescript`.

`just models-deep` includes the TLC translation (`model-placement-lease` in
`.wrq.toml`), which still models the prior offer protocol for the settlement
liveness check. The checked configuration uses smaller timers, two runners, at
most two attempts and both policy and retry settings. It enumerates the finite
state graph; it does not prove the production implementation. `Settlement`
requires a progressing clock, a recovered origin that stays up, healed links,
and fair origin polling of offers and take-back. It does not require runners
to recover or any particular message to arrive: if needed, the finite renewal
horizon and retry limit lead to failure. `OneOutcome` checks that the terminal
verdict cannot change.

`just models-results placement-lease` refreshes the [Quint projection](RESULTS.md)
and the [checked TLC instance](tla/RESULTS.md) through the queue. The TLC results
also record both historical checks of the original bounds separately: the
incomplete checkpoint job and the later passing cold start on `medium`.

In Quint, the runner durably prepares before the origin journals the *issued*
deadline and sends launch authorization. Preparation has a separate abstract
bound and does not consume the execution lease. A missing prepare reply can
be recovered from the saved preparation. An authorization retains its own attempt
epoch and deadline even when a later attempt reuses that runner. Only a matching
live authorization can launch; a lease renewal cannot. An abandoned preparation
or an expired authorization that never arrived leads to removal without starting.
After peer loss, an opted-in retry must run locally, never on the peer again.
A report carries the deadline used by that attempt. The origin may refuse it
early (at that deadline minus the clock error bound), so an origin with a
slower clock cannot accept a report after the runner's local expiry. Runner
stopping still counts as execution until stopped. A verified stop can seal the
execution lease and begin a distinct 75-second settlement grant. The enforcer
retains the stopped containers during this window; the runner may clean up after
saving logs and its terminal snapshot. Cleanup and a fresh report complete
settlement. These rules are inputs to, not runtime changes.
