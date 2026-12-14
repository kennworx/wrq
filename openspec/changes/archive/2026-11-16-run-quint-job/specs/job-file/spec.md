## RENAMED Requirements

- FROM: `### Requirement: Other kinds are listed but not run yet`
- TO: `### Requirement: Model-checking declarations`

## MODIFIED Requirements

### Requirement: Model-checking declarations
TLA and Quint declarations SHALL be checked and available for submission, while the container-only accessor SHALL refuse them. A Quint declaration SHALL name a `.qnt` model, main module, init, step and invariants, and MAY name a temporal property, state constraint, engine, size, timeout, priority and `must_fail`. The engine SHALL default to tlx. The expected property SHALL be one of its declared invariants or its temporal property; without `must_fail` every check must pass.

#### Scenario: A TLA job asked for
- **WHEN** `model` is a valid `tla` job
- **THEN** its TLA declaration is available and the container jobs still load

#### Scenario: A Quint job with an expected violation
- **WHEN** `must_fail` names a declared invariant
- **THEN** the Quint declaration retains that expectation for settlement and identity

#### Scenario: An undeclared expected property
- **WHEN** `must_fail` names neither a declared invariant nor the temporal property
- **THEN** the job file is refused
