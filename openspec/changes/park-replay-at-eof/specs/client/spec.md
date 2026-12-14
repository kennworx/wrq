## ADDED Requirements

### Requirement: Park replay at the end of the retained log

A replay waiting for a record SHALL NOT occupy a thread of the ordinary HTTP handler pool during the wait. It SHALL resume on publication of a record at its cursor or at a one-second deadline, without periodic rechecks. Its cursor and response SHALL remain compatible with existing clients.

#### Scenario: The retained log stays at the same cursor

- **WHEN** the client reaches the end of its attempt's retained log and no record at its cursor is published before the deadline
- **THEN** it receives the same empty replay response without polling the coordinator during the wait

#### Scenario: The attempt publishes a new record

- **WHEN** the attempt publishes a record at the waiting client's cursor before the deadline
- **THEN** the waiting request is notified and replies with the record and normal continuation cursor

#### Scenario: A client makes repeated empty replays

- **WHEN** the same peer repeats deliberate empty waits within a minute
- **THEN** the rate diagnostic names that peer and reports at most once per minute how many replay requests it made and how many deliberate empty waits were suppressed
- **AND** genuinely slow reads are reported without a rate limit

#### Scenario: The dedicated replay refusal queue overflows

- **WHEN** the replay cap and the separate refusal lane are both full
- **THEN** the listener abandons the excess replay write rather than blocking ordinary admission, and includes it in the aggregate suppressed count
- **AND** on persistent HTTP/1.1 an abandoned response can leave the client waiting until its own call bound, after which the wrq client can retry within its reconnect window. The owner's acceptance in #1735 requires #1742 to land first and lower the default call bound from 30 to 10 seconds. #1743 starts the Tokio/Axum migration with a written plan for a transport with a terminal outcome.
