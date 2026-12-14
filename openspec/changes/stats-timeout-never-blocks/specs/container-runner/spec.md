## REMOVED Requirements

### Requirement: Continue observation after a stats failure
**Reason**: A stats failure is no longer judged by inspecting the containers; a failed or timed-out call is
no sample for its container and never an error (issue #300).
**Migration**: See "A stats call that fails or times out is no sample".

## ADDED Requirements

### Requirement: A stats call that fails or times out is no sample
The runner SHALL take the usage of each running container with its own `docker stats` call, bounded by five
seconds, all calls running at the same time. A call that fails or times out SHALL be no sample for that
container and nothing else: the other containers' samples SHALL be used, observation SHALL continue, and no
request to the coordinator SHALL wait for a call. When no container answers, the previous live and peak usage
SHALL be retained.

#### Scenario: One stats call hangs
- **WHEN** the stats call of one container of an attempt does not answer and those of the others do
- **THEN** the usage is the sum of the others within the bound and observation continues

#### Scenario: A container was removed after the listing
- **WHEN** Docker stats fails or times out for a container that no longer exists
- **THEN** the runner retains its previous usage when no other container answered and continues observation

#### Scenario: A request while Docker is slow
- **WHEN** maintenance is waiting for a Docker call
- **THEN** the coordinator still answers `ls` and `status` with the last facts it has
