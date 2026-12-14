## ADDED Requirements

### Requirement: Queue snapshot age on the CLI
`wrq ls` SHALL print the age of the returned queue snapshot on stderr when the coordinator supplies it, without changing the listing or the `--json` shape.

#### Scenario: List from an older coordinator
- **WHEN** a listing response has no snapshot age
- **THEN** the client SHALL still decode and print its jobs
