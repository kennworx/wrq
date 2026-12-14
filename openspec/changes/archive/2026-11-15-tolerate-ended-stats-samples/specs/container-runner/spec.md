## ADDED Requirements

### Requirement: Retain usage when a stats stream ends
When Docker stats returns EOF, or reports that it cannot get the cgroup path unless the container
is running and a fresh inspection confirms a sampled container has stopped, the runner SHALL
retain the prior usage and continue observation. Other stats errors SHALL be returned with their
Docker diagnostic.

#### Scenario: Stats stream ends during observation
- **WHEN** Docker stats returns EOF while sampling an attempt
- **THEN** the runner retains its previous live and peak usage and continues observation

#### Scenario: A sampled container has stopped
- **WHEN** Docker stats reports it cannot get the cgroup path unless the container is running
- **AND** fresh inspection confirms a sampled container is no longer running
- **THEN** the runner retains its previous live and peak usage and continues observation

#### Scenario: Another stats fault occurs
- **WHEN** Docker stats fails for another reason, or the cgroup error is not confirmed by inspection
- **THEN** observation returns the original Docker error and diagnostic
