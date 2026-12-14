## ADDED Requirements

### Requirement: Ordinary coordinator calls have a ten-second default deadline

The client SHALL set a default deadline of 10 seconds per ordinary coordinator call, overridable with `WRQ_CALL_SECS`. The reconnect window and foreground lease grace SHALL NOT change. Calls that need longer, including submission intake and client download, SHALL use separate bounds rather than inheriting the shorter default.

#### Scenario: A reply is lost
- **WHEN** an ordinary coordinator call receives no reply and no override is set
- **THEN** the call reaches its deadline at 10 seconds

#### Scenario: The user keeps the prior deadline
- **WHEN** the client makes an ordinary call with `WRQ_CALL_SECS=30`
- **THEN** its per-call deadline is 30 seconds

#### Scenario: Waiting for a long job over HTTP
- **WHEN** a client follows an active job over HTTP
- **THEN** it reads successive bounded polls rather than keeping one call open until the job ends
