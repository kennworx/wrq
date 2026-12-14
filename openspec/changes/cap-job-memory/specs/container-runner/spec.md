## ADDED Requirements

### Requirement: Shared job memory cap

When the CPU quota helper is configured, the runner SHALL request a memory limit equal to the job's admitted memory on the same slice as the CPU quota before starting containers. The helper SHALL acknowledge the memory request only after verifying the exact kernel limit. Each service's memory limit SHALL remain no greater than the job's limit.

#### Scenario: The helper verifies the group limit

- **GIVEN** the helper has created the job's CPU quota slice
- **WHEN** the helper verifies the requested limit in the slice's `memory.max`
- **THEN** the job's containers start under that slice and keep their individual limits

#### Scenario: The helper safely refuses the group limit

- **GIVEN** CPU quota creation succeeded
- **WHEN** the helper explicitly refuses the memory request before writing or after clearing the limit and verifying the reset
- **THEN** the runner logs that the group cap was not verified and starts the job with its CPU quota and existing individual limits

#### Scenario: The helper cannot confirm a reset

- **GIVEN** CPU quota creation succeeded
- **WHEN** the helper cannot confirm that a failed memory change was cleared or its reply is missing or invalid
- **THEN** the runner ends the attempt without starting containers and cleans up as for other start failures

#### Scenario: No helper is configured

- **WHEN** the runner starts a job without the helper enabled
- **THEN** it keeps the existing per-container memory limits without requesting a group cap
