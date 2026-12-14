## ADDED Requirements

### Requirement: Record configured images after readiness

The combined service SHALL publish `service up` before recording configured image identities. Image inspection and record creation SHALL NOT delay ledger opening, readiness or admission. This deferred step SHALL appear in `startup.log` and `wrq version --runner` with its elapsed time when finished, without replacing the readiness step. A switch requested during reconciliation SHALL be refused. A planned live switch SHALL wait at most 35 seconds from the start of outgoing recording, while the service continues answering. On expiry it SHALL report the timeout and proceed. Failure to start or complete recording SHALL NOT stop the service. An unusable record SHALL NOT be published, so a later start can retry it. Image retention SHALL continue to fail closed without complete version records.

#### Scenario: Image inventory is slow

- **WHEN** the service recovers and the configured image inventory takes time to inspect
- **THEN** the service becomes ready and answers while recording is still in progress
- **AND** successful recording publishes the version's image identities for retention
