## ADDED Requirements

### Requirement: Load-aware tests-pool admission per host

The coordinator SHALL accept `[admit_by_load]` for a pool host with a `limit` tests pool. It SHALL apply the combined service's tests-pool admission brake and overbooking rules using that host's settings and its runner's tests-pool CPU load, without enabling load freezes.

#### Scenario: One host is braked and the other is idle

- **WHEN** one eligible host's tests-pool load engages its brake and another host has room and no brake
- **THEN** the first host cannot admit the job to its tests pool and the second can

#### Scenario: A host's load sample expires

- **WHEN** a host's last tests-pool load reading expires
- **THEN** the coordinator treats that host's load as unknown; ordinary admission can proceed but overbooking cannot

#### Scenario: An overbooked start is confirmed

- **WHEN** a runner confirms an overbooked tests-pool start
- **THEN** that host's startup ramp and settling window use the coordinator's confirmation time, not the runner's clock

#### Scenario: Placement trials encounter a braked host

- **WHEN** a host's brake blocks an otherwise fitting job during placement
- **THEN** the host counts the hold once while the job waits and the brake remains engaged, even if placement chooses another host or none
