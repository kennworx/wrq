## ADDED Requirements

### Requirement: Guarded one-time job image cleanup

The single-host runner SHALL apply job image cleanup in one request only with `--yes` and `--engine-quiescent`, while the queue is held and drained. Without both flags the CLI SHALL only preview. The acknowledgement SHALL require one participating runner per engine, no other runner with live claims or unresolved reservations on that engine, and no other runner or direct engine writer acting during apply. Shared-engine apply SHALL NOT be supported.

#### Scenario: Apply a locked preview

- **WHEN** an operator applies with both flags on a held, drained queue
- **THEN** the runner SHALL fence its alias publication and claim and reservation gate across the request, preview using the sweep's eligibility, re-inspect every candidate immediately before its batch delete, and skip changed tags and protected images
- **AND** it SHALL remove only by immutable ID without forcing or implicit parent pruning, stream progress, and report acknowledged removals, estimated bytes and changed-tag skips even if a later batch fails

#### Scenario: Refuse or leave an unknown batch reserved

- **WHEN** a claim store is unreadable or the runner cannot take the required locks
- **THEN** it SHALL not remove images
- **AND** a dispatched batch without acknowledged success SHALL retain its sweep reservations

#### Scenario: Stop during apply

- **WHEN** the runner stops during apply
- **THEN** it SHALL drain any dispatched batch before releasing the engine and SHALL NOT dispatch another batch

#### Scenario: Lose the terminal report

- **WHEN** the client loses observation without a terminal reply
- **THEN** it SHALL report an unknown outcome and SHALL NOT replay the request
