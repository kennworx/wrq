## ADDED Requirements

### Requirement: Private generated capabilities and queue status

When the private replay backend is enabled, the coordinator SHALL serve the generated `clientCapabilities` and `clientQueueStatus` operations through the same published read implementations as the legacy listener, without waiting for the coordinator to process an operation. The private listener SHALL bound read and encoding work off the executor independently of replay admission.

#### Scenario: A client reads capabilities or queue status

- **WHEN** the same request for either read is made to both listeners against the same publication
- **THEN** the generated operation preserves the legacy status, stable headers and wire payload, aside from time-varying fields
- **AND** the queue hold and drain data remain readable by existing clients.

#### Scenario: A published view is unavailable

- **WHEN** either generated read cannot find the published host snapshot
- **THEN** both listeners return the same 503 fault without asking the coordinator to publish it.
