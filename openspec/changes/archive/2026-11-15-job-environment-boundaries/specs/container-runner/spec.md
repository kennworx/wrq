## ADDED Requirements

### Requirement: Saved environments cannot redirect Compose
Before every Compose call, the runner SHALL refuse saved environment names beginning with
`DOCKER_` or equal to `HOME` or `PATH`, without printing values. This SHALL also apply to attempts
saved before job-file validation reserved those variables. No Compose process SHALL start for
such an environment; observation, cancellation and cleanup SHALL keep the runner's daemon.

#### Scenario: Recover an unsafe environment
- **WHEN** a saved attempt contains a Docker control variable in its environment
- **THEN** a Compose call is refused before spawning, identifying the name without its value
