## ADDED Requirements

### Requirement: HTTP route costs in runner status

The coordinator SHALL retain process-lifetime HTTP handler costs keyed only by fixed route template and response status class. It SHALL place unknown paths in one template and SHALL NOT retain raw URLs, IDs or tokens in the report. It SHALL count requests and response body bytes, use thread CPU time for handler CPU microseconds, and report approximate p50 and p99 handler wall-time microseconds. Memory SHALL be bounded independently of traffic volume and input diversity.

#### Scenario: Clients make concurrent HTTP requests

- **WHEN** clients concurrently call known routes and different unknown paths
- **THEN** `wrq status --runner` shows their counts per template and status class, highest total CPU first, with one template for unknown paths

#### Scenario: Clients and coordinators differ in version

- **WHEN** current runner status is emitted as JSON
- **THEN** `http_route_costs` is optional; a previous client ignores it, and a current client accepts an older reply without it
