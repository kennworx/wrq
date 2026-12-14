# tla-input Specification

## Purpose
Read TLA declarations, package their model inputs deterministically and identify submissions by
content and engine version, allowing the coordinator to reuse only completed checking results.
## Requirements
### Requirement: TLA declarations
TLA jobs SHALL declare a spec and nonempty configurations, and MAY declare model_dir, extends,
size, engine, timeout, priority and tlc_opts. The engine SHALL default to tlx; tlc is selectable.
Configuration tables MAY override size, engine and timeout. Unknown fields and duplicate
configuration names SHALL be refused before submission, including entries with different engines.

#### Scenario: Per-configuration defaults
- **WHEN** a configuration omits its engine and size
- **THEN** it inherits the job declaration's values

#### Scenario: A configuration named twice
- **WHEN** tlx and TLC entries both name `Spec.cfg` in one job
- **THEN** parsing refuses the duplicate configuration name before any submission

### Requirement: Deterministic input and content id
The client SHALL package the model directory's and EXTENDS directories' regular .tla files,
excluding hidden and TTrace files, plus one configuration as model/job.cfg. The package SHALL
have stable metadata and ordering, configurable byte and entry limits, and no unsafe names.
The id SHALL hash the spec, file hashes, normalized deterministic options, expectation and
engine identity. Renaming a configuration or changing size SHALL preserve its id.

#### Scenario: Distinct engines
- **WHEN** identical inputs are checked by tlx and TLC
- **THEN** their ids differ

### Requirement: Submission and cache
Submit SHALL accept TLA jobs and --size. Run SHALL refuse TLA and Quint by default with advice
to use submit and wait, controlled by host config. The coordinator SHALL verify submitted
identity and content, use the ledger's TLA size demand, and reuse only passed or unexpected
results. Timeouts, cancellation, oom and host errors SHALL be requeued.

#### Scenario: Cached result
- **WHEN** the same content with a Passed or Unexpected result is submitted again
- **THEN** that result is returned without new admission

#### Scenario: Cancelled content
- **WHEN** cancelled content is submitted again
- **THEN** it is queued again with no previous outcome
