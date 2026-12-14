## Why

Thread CPU identifies the coordinator's HTTP pool, but not the paths keeping it busy (#1734, part of #1645).

## What changes

- Report requests, handler CPU, response body bytes and latency by route template and status in runner status.
- Measure only. Endpoint optimization is a separate change after the operator observes the table.

## Capabilities

### Modified Capabilities

- `client`: expose HTTP route costs in runner status without changing older clients.
