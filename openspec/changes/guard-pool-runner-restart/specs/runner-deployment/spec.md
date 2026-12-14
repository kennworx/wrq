## ADDED Requirements

### Requirement: Guard a planned pool runner restart

A planned standalone runner restart SHALL bind to the local Quadlet and
confirm the pool coordinator addresses that same container before taking or
reusing a durable manual hold on the pool. It SHALL retain the hold.

#### Scenario: A pool runner is executing a one-job

- **WHEN** an admitted or stopping Forgejo one-job is on the selected host, or a local one-job container is still live
- **THEN** the command identifies the job and refuses to restart

#### Scenario: The proof is unavailable

- **WHEN** the pool address, durable hold, active jobs or local containers cannot be verified
- **THEN** the command refuses to restart

#### Scenario: The replacement adopts the same job

- **WHEN** a guarded restart replaces the runner while an ordinary container job is running
- **THEN** the replacement uses the same durable runner identity and adopts the running container by label
- **AND** the command reports success only when the replacement answers through the coordinator's configured address and protocol with its original runner identity, and the original hold is still in force
