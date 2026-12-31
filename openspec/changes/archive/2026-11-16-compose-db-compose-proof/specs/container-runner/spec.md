## ADDED Requirements

### Requirement: Exercise the Compose database example in the gate
The repository SHALL provide an independent runnable example of a built container
job with a real PostgreSQL sidecar. Gate tests SHALL submit it through wrq and
verify health-gated startup, declared output, resource overrides and cleanup.
The privileged variant SHALL require both job and host consent.

#### Scenario: Ordinary database job
- **WHEN** the example is submitted with its declared environment on a Docker host
- **THEN** nested Compose inheritance and build paths resolve, the healthy database is reachable and the job exits zero with its output copied out
- **AND** inspected services have their declared CPU pinning and CPU/memory limits
- **AND** containers, network, per-run volumes and the built image are removed while persistent volumes remain

#### Scenario: Privileged database job
- **WHEN** either required consent is missing
- **THEN** submission refuses the job and identifies the missing consent
- **WHEN** both consents are present
- **THEN** the job runs, status names its privileged service and resource limits remain set
