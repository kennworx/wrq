## ADDED Requirements

### Requirement: Private generated replay listener

The coordinator SHALL support an optional private HTTP/1.1 backend for the generated replay operation alongside the existing backend. It SHALL use the same tick, published job view, replay index and 256 replay slots, without changing the replay wire format or the legacy wait bound.

#### Scenario: Replay capacity is full

- **WHEN** a replay is offered to the private backend with no free replay slot across either backend
- **THEN** it is refused before extraction with the legacy 503 body and the connection is closed; if an earlier ordered response or a stalled peer prevents sending the refusal, that connection terminates by deadline without blocking ordinary requests.

#### Scenario: A replay parks at the end of visible output

- **WHEN** a replay on the private backend registers for publication and rechecks its cursor without finding more output
- **THEN** it awaits a publication or its original one-second deadline without holding a thread, active read permit, lock or tick reply slot; disconnect and shutdown drop the parked request.

#### Scenario: The private replay diagnostic writer is busy

- **WHEN** a private replay completes with slow read work while the diagnostic writer is busy
- **THEN** the listener counts the omitted line without waiting for the writer or queuing that line. The next eligible replay rate rollup reports and clears the listener-wide omission count, including omissions for peers evicted from the rate table.
