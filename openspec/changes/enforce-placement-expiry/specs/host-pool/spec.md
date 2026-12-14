## ADDED Requirements

### Requirement: Independent placement expiry enforcement

The host-local placement expiry enforcer SHALL run independently of the pool runner service. For a registered placement with an expired local deadline, it SHALL seal the lease and force-remove the attempt's own containers. Detection and completed stop SHALL take no more than five seconds after local expiry when the filesystem, scheduler and local engine satisfy the stop bound. The enforcer SHALL record a stop only after a fresh successful engine check confirms the containers are absent. Engine errors SHALL NOT establish proof of a stop.

#### Scenario: Pool runner is down at expiry

- **WHEN** a registered lease expires while the pool runner service is down
- **THEN** the independent service seals the lease and removes all containers belonging to that runner, host and attempt, without stopping another runner's containers
- **AND** the recorded stop time comes from the post-removal engine check

#### Scenario: A renewal was recorded before expiry

- **WHEN** the enforcer reads a renewed deadline that is still live
- **THEN** it leaves the lease and the attempt's containers untouched

#### Scenario: Stop could not be verified

- **WHEN** removal or its verification fails
- **THEN** the lease stays sealed without stop proof and the enforcer retries

#### Scenario: The lease protocol has not been enabled

- **WHEN** an operator stages the enforcer before enabling placement leases
- **THEN** no production placement registers a lease or advertises support, and the coordinator retains the legacy host-loss behavior
