## ADDED Requirements

### Requirement: Truthful service wait diagnostics

The combined service SHALL show the same service blocker in queue, status and API views when that blocker prevents an otherwise eligible admission.

#### Scenario: A service fence prevents admission

- **WHEN** a job waits for maintenance, image cleanup or a runner version switch
- **THEN** its service reason starts with `Not building: waiting for`, names the blocker and pass or switch target, and includes the age of that blocker
- **AND** it does not display a separate `building image` reason during that wait, even when the job record is cached

#### Scenario: A service fence overlaps a queue hold

- **WHEN** the queue is explicitly held while a service fence is active
- **THEN** the hold remains the reason jobs cannot start

#### Scenario: Preparing without a build client

- **WHEN** image preparation has not launched a build client or the client has already been reaped
- **THEN** the coordinator does not report `building image` based on that preparation

### Requirement: Upkeep pass timing

The combined service SHALL journal upkeep pass start and end times, elapsed time and admission write-lock hold time.

#### Scenario: Orphan inventory and sweep run during runner upkeep

- **WHEN** runner upkeep walks and sweeps orphaned images
- **THEN** its journal distinguishes the inventory, sweep and write-lock hold from the retention tail and its local-attempt write-lock hold
- **AND** recording the timing does not wait for the journal writer
