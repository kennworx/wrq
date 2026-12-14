## ADDED Requirements

### Requirement: Kernel CPU quota for a whole job

With the CPU quota helper configured, the runner SHALL verify a shared kernel CPU quota equal to the job's declared CPUs before starting the attempt. It SHALL keep existing individual container quotas and apply the shared parent to Compose services and Forgejo task containers.

#### Scenario: Shared CPU quota

- **WHEN** an eight-CPU attempt starts multiple CPU-bound containers on a larger cpuset
- **THEN** their total sustained CPU use is limited to eight CPUs
- **AND** the runner retires the slice after removing the attempt's containers

#### Scenario: Quota unavailable

- **WHEN** the configured quota helper cannot verify the required limit
- **THEN** the attempt does not start its workload
