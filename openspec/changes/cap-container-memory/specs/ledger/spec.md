## ADDED Requirements

### Requirement: A container job above the host's cap runs at the cap

When the host config sets `container.memory_cap`, a container job whose declared memory is above the cap SHALL be admitted with the cap as its memory, not refused, and its services share it as the job's quota. A job file SHALL NOT raise a job above the cap. A job at or below the cap, a host without the key, and a TLA or Quint job (sized by `[sizes]`) SHALL be unchanged.

#### Scenario: A 22 GiB declaration

- **WHEN** the cap is 8 GiB and a container job declares 22 GiB
- **THEN** it is admitted holding 8 GiB, and its services share 8 GiB

#### Scenario: A 4 GiB declaration

- **WHEN** the cap is 8 GiB and a container job declares 4 GiB
- **THEN** it is admitted holding 4 GiB, with the limits it declared

#### Scenario: A TLA job

- **WHEN** the cap is below a TLA size's memory
- **THEN** a TLA job is admitted with its size's memory
