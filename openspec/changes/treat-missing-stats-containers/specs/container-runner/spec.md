## MODIFIED Requirements

### Requirement: Continue observation after a stats failure
When Docker stats fails, the runner SHALL inspect the sampled containers. If inspection confirms
that a sampled container has stopped or no longer exists, it SHALL retain prior usage and continue
observation. Otherwise it SHALL return the original stats error with its full Docker diagnostic.

#### Scenario: Stats stream ends during observation
- **WHEN** Docker stats returns EOF while sampling an attempt and inspection confirms a sampled container stopped or disappeared
- **THEN** the runner retains its previous live and peak usage and continues observation

#### Scenario: A sampled container has stopped
- **WHEN** Docker stats reports a missing container, a stopped container or an inaccessible cgroup path
- **AND** fresh inspection confirms a sampled container is no longer running or no longer exists
- **THEN** the runner retains its previous live and peak usage and continues observation

#### Scenario: Another stats fault occurs
- **WHEN** Docker stats fails and inspection confirms all sampled containers are running, or inspection fails for another reason
- **THEN** observation returns the original Docker error and diagnostic
