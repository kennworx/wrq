## Why

#57: a TLA or Quint job that declares no size starts at a size chosen from how long the job took before. The coordinator chose it by scanning its in-memory job records for the last ended job with the same name, using the wall time of the last attempt. A run that was paused and resumed counted only its last attempt, and a run that did not finish counted like one that did. #87 built the run history for exactly this: one entry per run, with its whole running time and whether it completed.

## What Changes

- The start size reads the run history (`Store::runs`) for the job's key (project, job name, configuration), keeps the complete runs, takes the newest by end time and uses its `running_ms`, which includes the running time before a pause. The size rule itself is a pure function of the host config, `HostConfig::start_size`.
- A declared size and `wrq submit --size` still win; that order is unchanged.
- A run that did not complete (a timeout, a failure, a stop at a cap) no longer sets the size; an older complete run does, or small when there is none.

## Capabilities

### Modified Capabilities

- `coordinator-api`: the start size of an undeclared TLA or Quint job.

## Impact

`wrq-core` (`host_config.rs`), `wrq-coordinator` (`submit.rs`), `DESIGN.md`, the coordinator README. No stored or API shape changes, no protocol change. A job whose content was submitted again under another name no longer lends its duration to the new name: the history is keyed by the job name, and a cache hit adds no entry.
