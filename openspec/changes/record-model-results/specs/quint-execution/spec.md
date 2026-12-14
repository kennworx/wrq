## MODIFIED Requirements

### Requirement: Submit Quint model checks
The job file SHALL declare the Quint model and checking options. The client SHALL package its inputs, and the client and coordinator SHALL identify the job from them.

#### Scenario: Package Quint inputs
- **WHEN** the client packages a declared Quint job
- **THEN** it includes the model path, main module, init, step, invariants, optional temporal property and state constraint, engine, size and optional expected violated property, plus the Git-visible `.qnt` files under the model's directory and the files they import transitively (`from` paths, relative to the importing file), with repository-relative paths
- **AND** it refuses a missing, Git-ignored or out-of-tree import and accepts only regular source files
- **AND** the client and coordinator identify it using those files, options, expectation, pinned fork commit, Apalache version and engine identity

#### Scenario: Expectation changes
- **WHEN** an otherwise identical job names a different expected property
- **THEN** it has a different content ID
