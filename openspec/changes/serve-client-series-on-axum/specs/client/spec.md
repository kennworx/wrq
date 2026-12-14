## ADDED Requirements

### Requirement: Private client series

When the private listener is enabled, the coordinator SHALL serve the generated `clientSeries` operation. It SHALL preserve legacy `id` validation, level order, the reply and error envelopes, and request and response caps. Private series work SHALL use bounded off-executor dispatch independent of other private reads.

#### Scenario: Read a retained level series

- **WHEN** a client requests a retained run's series from the private listener
- **THEN** the client receives the legacy response envelope with the run id and its levels in stored order, or an empty level list if the stored series is empty.

#### Scenario: Series admission is full while the tick is delayed

- **GIVEN** all private series permits are held by requests waiting for the tick
- **WHEN** another series request and an unrelated published read arrive
- **THEN** the series request receives 503 without waiting for a permit, and the published read can proceed.
