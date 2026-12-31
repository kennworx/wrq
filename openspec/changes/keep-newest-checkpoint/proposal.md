## Why

Issue #364: `wrq-state` on the job host held 120 GB, the checkpoints of resumed Quint jobs (and the manager's
backups). A TLC or Quint checkpoint is tens of GB. wrq already keeps one per job (the newest complete one)
and removes the rest at the next maintenance pass, but nothing pinned that rule and nothing showed what a
job's checkpoint costs.

## What Changes

- Tests pin the rule: a job resumed twice keeps one checkpoint, a resumed attempt with no complete
  checkpoint keeps the last complete one, a job that ends keeps none.
- A settled attempt records the bytes its checkpoint snapshot holds; the job carries them while it keeps
  the checkpoint, and `wrq status --json` shows them as `checkpoint_bytes`.
- The operator guide says what a resumed job keeps and how to read the size.

## Capabilities

### Modified Capabilities
- `tla-execution`: a job keeps only its newest complete checkpoint, and says its size.

## Impact

`crates/wrq-runner` (`checkpoint.rs`, `lifecycle.rs`, `model.rs`), `crates/wrq-coordinator`
(`coordinator.rs`, `model.rs`), the operator guide.

## Non-goals

A cap on a running job's engine data is #278. The manager's backups are not wrq's.
