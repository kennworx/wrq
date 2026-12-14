## ADDED Requirements

### Requirement: Preserve Forgejo behavior across the adapter boundary

The coordinator SHALL use a forge interface for waiting-job polling, provisioning, start, outcome lookup, and queued and running cancellation. Forgejo SHALL remain the only production implementation. Introducing the interface SHALL NOT change Forgejo host configuration, stored job records, the runner protocol, or existing behavior.

#### Scenario: A configured Forgejo job goes through intake and execution

- **WHEN** the coordinator polls an existing Forgejo configuration and admits a waiting job
- **THEN** the existing scope, credential checks, durable handle deduplication, host pin and one-job launch remain in effect
- **AND** after cleanup the task conclusion still determines the outcome and the one-job exit is retained as evidence

#### Scenario: An existing Forgejo job is cancelled

- **WHEN** the coordinator cancels a queued or running Forgejo job, or a complete poll withdraws an absent queued job
- **THEN** a queued job is withdrawn locally and a running job still follows the runner's existing stop path; poll withdrawal does not cancel running jobs