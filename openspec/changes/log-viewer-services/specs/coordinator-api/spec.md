## ADDED Requirements

### Requirement: Service-named log records

Each log window and tail batch SHALL carry a `services` array parallel to `streams`, naming the
service of each record, and `service_counts`, the records per service that pass the stream filter.
A request MAY filter by `service`; retention markers always pass. A job's detail SHALL carry the
`service` that runs its command and its `sidecars`. Fields and filter are additive: a client that
reads a log without `services` treats every record as unnamed.

#### Scenario: Ask for one service
- **WHEN** a client requests a window filtered to the service `db`
- **THEN** its total and indexes count that service's records and any retention markers
- **AND** `service_counts` still counts every service's records
