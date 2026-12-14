## ADDED Requirements

### Requirement: Split combined state offline

wrq SHALL prepare a fresh coordinator state and runner state from an offline combined snapshot without changing the input snapshot.

#### Scenario: A held combined queue has an active attempt

- **WHEN** the operator splits an offline snapshot into a new destination
- **THEN** the coordinator copy retains the queue, jobs, history, samples, archives and CI handles
- **AND** the original host keeps its reservations and the runner copy keeps its attempt records and runner identity
- **AND** pool recovery observes the original labelled attempt without dispatching a new start

#### Scenario: Preparation fails

- **WHEN** the tool cannot complete and validate both copies
- **THEN** it does not publish the split as ready and the input remains available for recovery
