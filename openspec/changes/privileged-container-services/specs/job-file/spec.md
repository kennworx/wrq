## ADDED Requirements

### Requirement: Declare privilege per service
The job file SHALL accept boolean `privileged`, false by default, for a container
job's named service and separately in each sidecar table. The declaration SHALL
identify only that service and SHALL NOT remove any CPU or memory requirement.

#### Scenario: A privileged sidecar
- **WHEN** `jobs.gate.sidecars.db` declares `privileged = true`
- **THEN** privilege consent applies to `db` only and its CPUs and memory remain required

#### Scenario: No declaration
- **WHEN** neither service table declares privilege
- **THEN** neither service has consent to run privileged
