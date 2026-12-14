## ADDED Requirements

### Requirement: Decode runtime log timestamps within frame boundaries
The runner SHALL accept valid timestamped multiplexed log frames from Docker, Docker Desktop
and Podman for its non-TTY containers. It SHALL read each RFC3339 timestamp through its space
delimiter within the declared frame length, with a fixed prefix-size bound. It SHALL preserve
stdout/stderr identity, per-stream order, timestamp values, newline termination and job text,
including timestamp-shaped job text at continuation boundaries.

#### Scenario: Podman emits a short timestamped frame
- **WHEN** a frame contains a seconds-resolution timestamp with a numeric UTC offset
- **THEN** the runner retains the original text and stream with the equivalent timestamp
- **AND** a valid frame shorter than Docker's fixed timestamp prefix is accepted

#### Scenario: A container emits no output
- **WHEN** a successful logs response has an empty body
- **THEN** it produces no output records and no log fault

### Requirement: Contain log collection faults within the attempt
The runner SHALL contain failed log collection within its attempt, including invalid or
truncated frame headers, timestamps or payloads, with an error outcome and an explanatory
diagnostic. The runner SHALL save the ended attempt before labelled cleanup, and SHALL NOT
terminate the coordinator from the log fault or leave the attempt Running. Subsequent observation
SHALL preserve that outcome.

#### Scenario: A corrupt log frame is observed
- **WHEN** an active attempt's log response contains a corrupt frame
- **THEN** it ends error with a line describing the log fault
- **AND** subsequent observation returns the same saved outcome without rereading the frame
- **AND** other attempts remain available for observation
