## ADDED Requirements

### Requirement: Runner startup reporting

The service SHALL atomically publish its current startup step in `startup.json`, including when the step began and a completed count for ledger migration and running-job reconciliation. Only the state-lock holder SHALL write `startup.json`. `HTTP bind` and `claim` remain diagnostics, not shared reports. Published steps SHALL be named `image retention schedule`, `ledger open`, `migration`, `ledger vacuum`, `version-history import`, `ledger load`, `runner open`, `reconcile` and `service up`. The report SHALL identify the running version and process, and include the launcher-supplied start identity if present. `wrq version --runner` SHALL display the current step, count when available and start time once the service can answer. Post-ready image recording SHALL be reported separately and SHALL NOT replace `service up`. This requirement does not change launcher selection, signal forwarding or bad-marker behavior.

#### Scenario: Recovery is making progress
- **WHEN** more running-job checks complete while the service is Recovering
- **THEN** the `reconcile` report SHALL reflect the completed count without changing the step start time

#### Scenario: Readiness cannot be published
- **WHEN** recovery finishes but the service cannot publish `service up`
- **THEN** startup SHALL fail without admitting work
