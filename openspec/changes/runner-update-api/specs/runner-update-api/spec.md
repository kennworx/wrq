## ADDED Requirements

### Requirement: Runner update HTTP controls

The combined service SHALL expose the running version, latest applicable check, update hold, builds in flight and recent build records; it SHALL support on-demand checks and build progress reads without waiting for a Forge lookup on the coordinator loop.

#### Scenario: Forge request in flight
- **WHEN** the configured Forge delays a check
- **THEN** the service continues to answer status and renew foreground leases; another build lookup is refused while one is in flight

#### Scenario: Build progress
- **WHEN** a build Job passes and its version is then published
- **THEN** progress reports `passed` before publication and `staged` only with a complete staged directory

#### Scenario: Pending build displaced
- **WHEN** a newer request replaces a pending request before it starts
- **THEN** progress reports `superseded` across restarts for the most recent 200 displaced requests, rather than `unknown`

#### Scenario: Persistent hold
- **WHEN** an operator holds updates and the coordinator restarts
- **THEN** scheduled checks remain disabled until unheld, while manual commands remain available

### Requirement: Verified build request

The service SHALL submit builds through the trusted runner version queue. A newer head without green gate evidence or an explicit commit SHALL require `allow_unverified`. The service SHALL refuse any build whose candidate workspace package version cannot be read, even with the override.

#### Scenario: Red head
- **WHEN** a newer head has a red gate
- **THEN** the service refuses without the override and may enqueue it with the override and a valid candidate workspace package version

#### Scenario: Candidate version unavailable
- **WHEN** Forge evidence cannot establish the candidate workspace package version
- **THEN** the service returns the version lookup failure and does not enqueue a build

### Requirement: Runner update CLI

The CLI SHALL use the configured HTTP URL for runner updates. `wrq update check`, `status`, `build`, `hold`, `unhold`, `apply` and `rollback` SHALL each make one request. The waiting form SHALL request a build once, follow progress for the returned version, and request apply for that exact version only after staging. `--build-only` SHALL stop at staging without requesting apply.

#### Scenario: Passed Job before publication
- **WHEN** the waiter reads `passed` and later `staged`
- **THEN** it prints separate progress lines for the passed build Job and staged version and does not apply before staging

#### Scenario: Build did not stage
- **WHEN** the waiter reads a failed or superseded build request
- **THEN** it exits nonzero without applying and distinguishes a fetch failure before Job creation from a build failure and from a superseded pending request

#### Scenario: Temporary loss of contact
- **WHEN** the coordinator temporarily stops answering progress reads
- **THEN** the waiter reconnects within the usual client reconnect window using bounded calls, without replaying the build or apply request

#### Scenario: Apply unavailable
- **WHEN** a waiting update without `--build-only` reaches staging and apply is refused
- **THEN** it reports the refusal and exits nonzero
