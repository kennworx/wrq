## ADDED Requirements

### Requirement: Recovery and maintenance tolerate transient Docker faults

The runner service SHALL log Docker-confirmed missing objects during reconciliation and cleanup and treat them as already gone. Other Docker command failures during startup recovery or periodic maintenance SHALL cause a retry with bounded back-off. A successful pass clears the consecutive failure count. If failures continue for ten minutes, the service SHALL return an error naming the last failure. Job starts are not replayed by this retry policy.

#### Scenario: A listed container has disappeared

- **WHEN** Docker reports that a container listed for inspection no longer exists
- **THEN** the runner logs the disappearance and continues without that container

#### Scenario: Docker is briefly slow

- **WHEN** Docker times out listing images during recovery or maintenance
- **THEN** the service retries the pass without exiting
- **AND** during startup recovery the combined service answers status requests without admitting jobs
- **AND** completed Docker calls within a startup pass and completed failed passes advance the launcher's stall watch without extending its overall cap

#### Scenario: A request holds the host-local maintenance lock

- **WHEN** a host-local maintenance retry cannot take the maintenance lock
- **THEN** the retry stays pending, the consecutive failure count is unchanged, and lock probes are paced independently

#### Scenario: Docker keeps failing

- **WHEN** a recovery or maintenance pass continues failing on Docker for ten minutes without a successful pass
- **THEN** the service returns an error identifying the last Docker failure
