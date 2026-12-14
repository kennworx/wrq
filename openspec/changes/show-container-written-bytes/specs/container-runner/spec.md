## ADDED Requirements

### Requirement: Report written bytes per container

The runner SHALL report observed written bytes by container name using the same cgroup counters as the job total. It SHALL retain observed values through attempt cleanup. The job detail API and Resources panel SHALL show the values for running and ended attempts.

#### Scenario: A job and its sidecar write different amounts

- **WHEN** the main container and a sidecar have readable cgroup write counters and readable `memory.current`
- **THEN** their observed written bytes are reported separately while running and remain available after cleanup
- **AND** if the runner restarts and samples only the main container, the previously saved sidecar count remains available

#### Scenario: A replacement reuses a name after runner recovery

- **WHEN** a new container ID reuses a sampled container's name after runner recovery in the same attempt
- **THEN** the breakdown adds both IDs' observed bytes under that name, without counting any device counter from the same ID twice

#### Scenario: A container has no readable write counter

- **WHEN** no reading has been obtained for a container, including when `memory.current` cannot be read
- **THEN** its write count is absent, rather than reported as zero
