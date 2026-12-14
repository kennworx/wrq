## Why

#350: `Outcome::Paused(String)` covers every stop at a checkpoint: the owner's pause, a stop at the size's running-time cap, a runner stop or host restart, and a resume that stopped before a checkpoint. Only the free text tells them apart, yet they mean different things: a manual pause waits for the owner, a cap stop is a size violation that needs a decision. The page and `wrq status` cannot show which jobs wait for one.

## What Changes

- Step 1 (this change): `Outcome::Paused` carries a `Pause`, a kind (`requested`, `cap`, `interrupted`, `resume_failed`) and the text kept for display. The supervisor names its stop for the first of the pause request and the cap; the runner and the coordinator set the other two kinds where they pause a job. A record that holds only the text reads as the kind its text always meant.
- Step 2: the job record carries `pause`; `wrq status` names the kind in the phase column; `wrq ls --paused` and `--at-cap`; the page has a Paused and an At its cap card and the top bar counts the cap stops as needing a decision; the resume form of a cap stop is filled in.
- Step 3: the Stats page, the stats answer and the run history count them apart (`paused` and `at_cap`).

## Capabilities

### Modified Capabilities

- `tla-execution`: the kinds of a pause and how an old record reads.
- `client`: protocol 5 serves only itself.

## Impact

`wrq-runner` (`pause.rs`, `supervisor.rs`, `lifecycle.rs`, `model.rs`), `wrq-core` (`protocol.rs`), `wrq-coordinator` (`coordinator.rs`, `API.md`), `docker.compose/TLA.md`, `docs/pve-operator.md`, `DESIGN.md`, `GLOSSARY.md`. The stored and API shape of a paused outcome changes from `{"Paused":"text"}` to `{"Paused":{"kind":"cap","text":"text"}}`; both read inside this build. Protocol 4 to 5: a client or runner on protocol 3 or 4 cannot parse the new shape, so protocol 5 refuses them with the update message instead of accepting the previous version for a release (the Coordinator's decision on #350). The supervisor's facts gain an optional `pause_kind`.
