# quint-execution Specification

## Purpose
Submit, identify and execute Quint model checks through the shared model-checking lifecycle.
## Requirements
### Requirement: Submit Quint model checks
The job file SHALL declare the Quint model and checking options. The client SHALL package its inputs, and the client and coordinator SHALL identify the job from them.

#### Scenario: Package Quint inputs
- **WHEN** the client packages a declared Quint job
- **THEN** it includes the model path, main module, init, step, invariants, optional temporal property and state constraint, engine, size and optional expected violated property, plus Git's tracked and non-ignored `.qnt` files with repository-relative paths; only regular files are accepted
- **AND** the client and coordinator identify it using those files, options, expectation, pinned Quint commit, Apalache version and engine identity

#### Scenario: Expectation changes
- **WHEN** an otherwise identical job names a different expected property
- **THEN** it has a different content ID

### Requirement: Prepare and check Quint models
The supervisor SHALL use the pinned offline patched Quint and its emit directory, then run the selected checker through the TLA lifecycle. Checkpoint recovery SHALL reuse the emitted directory without recompiling.

#### Scenario: Resume a paused job
- **WHEN** a Quint job resumes from a kept checkpoint
- **THEN** it uses the emitted files retained with that checkpoint

### Requirement: Settle Quint expectations
The job SHALL pass when all properties pass by default, or when its expected property is reported violated.

#### Scenario: Settle a completed verdict
- **WHEN** the checker completes with a verdict different from the expected one
- **THEN** the result is unexpected

#### Scenario: Quint identity changes
- **WHEN** the pinned Quint commit changes
- **THEN** the identity of every cached Quint verdict changes because the Quint commit is part of the cache id

#### Scenario: The patched Quint emits named invariants
- **WHEN** the patched Quint exports a model with declared invariants
- **THEN** the emitted `.cfg` lists one `INVARIANT q_inv_<Name>` per declared invariant and does not list the combined `INVARIANT q_inv`

#### Scenario: The supervisor handles combined and named entries
- **WHEN** the emitted `.cfg` lists named invariants alongside the combined `INVARIANT q_inv`
- **THEN** the supervisor removes the combined line right after the emit, leaves every other line unchanged, and keeps the rewritten `.cfg` in the emit directory that a resume reuses

#### Scenario: The emitted config has no named invariants
- **WHEN** the emitted `.cfg` has no named invariant lines
- **THEN** the supervisor leaves it unchanged

#### Scenario: Expected invariant
- **WHEN** `must_fail` names an invariant and the checker reports `q_inv_<Name>` violated for that name
- **THEN** the result is passed, matching the expected invariant against exactly `q_inv_<Name>`

#### Scenario: Expected invariant not named
- **WHEN** `must_fail` is absent and a declared invariant is violated, or `must_fail` names an invariant and the checker reports only the combined `q_inv` violated
- **THEN** the result is unexpected

#### Scenario: Expected temporal property
- **WHEN** `must_fail` names the temporal property and the checker reports `q_temporalProps` violated
- **THEN** the result is passed

#### Scenario: Different invariant violated
- **WHEN** a job expects one invariant to fail and the checker reports another
- **THEN** its result is unexpected
