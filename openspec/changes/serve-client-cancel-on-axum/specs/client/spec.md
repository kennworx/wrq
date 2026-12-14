## ADDED Requirements

### Requirement: Private per-job client cancel

When the private listener is enabled, the coordinator SHALL serve the generated `clientCancel` operation without changing the legacy route. The private operation SHALL preserve the legacy body cap, validation order, authorization and response envelopes. It SHALL carry the request origin and use the same tick to apply cancellation.

#### Scenario: Cancel admission is full

- **WHEN** another private cancel request arrives while all cancel permits are held
- **THEN** it receives a retryable 503 before body extraction and is not enqueued; unrelated private reads can still proceed.

#### Scenario: The client disconnects after enqueue

- **WHEN** the client disconnects or its response times out after the tick inbox accepts the cancellation
- **THEN** the tick processes the accepted request once and holds its admission through settlement; reply loss does not trigger a replay or reroute and does not imply nonexecution.
