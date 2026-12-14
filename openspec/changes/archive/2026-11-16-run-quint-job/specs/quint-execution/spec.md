## ADDED Requirements

### Requirement: Submit Quint model checks
The job file SHALL declare a Quint model path, main module, init, step, invariants, optional temporal property and state constraint, engine, size and optional expected violated property. The client SHALL package the declared model and Git's tracked and non-ignored `.qnt` files, preserving paths relative to the repository root; regular files only are accepted. The client and coordinator SHALL identify the job from those files, checking options, expectation, pinned fork commit, Apalache version and engine identity.

#### Scenario: Expectation changes
- **WHEN** an otherwise identical job names a different expected property
- **THEN** it has a different content ID

### Requirement: Prepare and check Quint models
The supervisor SHALL use the pinned offline fork and its emit directory, then run the selected checker through the TLA lifecycle. Checkpoint recovery SHALL reuse the emitted directory without recompiling.

#### Scenario: Resume a paused job
- **WHEN** a Quint job resumes from a kept checkpoint
- **THEN** it uses the emitted files retained with that checkpoint

### Requirement: Settle Quint expectations
The job SHALL pass when all properties pass by default, or when its expected temporal property is reported violated. The current fork emits a combined `q_inv`, not individual invariant names, so a violated invariant SHALL settle as unexpected when `must_fail` names that invariant. Named invariant settlement awaits the fork pin from #100. A different completed verdict SHALL be unexpected.

#### Scenario: Expected invariant under the current fork
- **WHEN** `must_fail` names an invariant and the current checker reports `q_inv` violated
- **THEN** the result is unexpected until #100 supplies individual checker names

#### Scenario: Expected temporal property
- **WHEN** `must_fail` names the temporal property and the checker reports `q_temporalProps` violated
- **THEN** the result is passed

#### Scenario: Different invariant violated
- **WHEN** a job expects one invariant to fail and the checker reports another
- **THEN** its result is unexpected
