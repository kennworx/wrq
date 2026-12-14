## ADDED Requirements

### Requirement: Status carries the running version

`GET /api/status` SHALL answer `{recovering, version}`, `version` being the version the service runs, and the verb `version` SHALL answer it as `runner_version`.

#### Scenario: Status of a switched runner

- **WHEN** `GET /api/status` is requested of a runner that switched to `0.1.0-1763500000`
- **THEN** the answer has `version` `0.1.0-1763500000`
