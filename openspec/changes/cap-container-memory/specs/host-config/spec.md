## ADDED Requirements

### Requirement: Container jobs may be capped at a memory limit

A host config SHALL accept `[container] memory_cap`, a memory written as a whole number of `MiB` or `GiB`, and SHALL default to no cap. A zero or malformed cap SHALL be refused with an error naming `container.memory_cap`. A config written before the key existed SHALL still read.

#### Scenario: No cap by default

- **WHEN** a config has no `container` table
- **THEN** container jobs are not capped

#### Scenario: A zero cap is refused

- **WHEN** `container.memory_cap` is `0GiB`
- **THEN** the config is refused with an error naming `container.memory_cap`
