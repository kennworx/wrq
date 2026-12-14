## ADDED Requirements

### Requirement: Private client runs

When the private listener is enabled, the coordinator SHALL serve the generated `clientRuns` operation. It SHALL preserve the legacy operation's required query fields, filters, newest-first order, validation, response envelope, caps and errors. Runs work SHALL use bounded off-executor dispatch independent of ordinary private reads.

#### Scenario: Read a retained configuration

- **WHEN** a client requests a configuration's runs on the private listener
- **THEN** the reply matches the legacy operation, including the reference hashes, comparability and newest-first order or an empty list.

#### Scenario: Read admission is full while the tick is delayed

- **GIVEN** all private runs permits are held by admitted requests waiting for the tick
- **WHEN** another runs request and an ordinary published read arrive
- **THEN** the new runs request receives 503 without waiting for a permit and the published read can proceed
- **AND** admitted runs requests on open connections still receive their replies when the tick finishes, even after the request-body deadline.
