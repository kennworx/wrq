## ADDED Requirements

### Requirement: Log lines by service, stderr not an error

The log view SHALL show a stderr line in the normal text colour and SHALL colour a line red only when
its own text says error, whatever its stream. It SHALL tag each line with its service in a muted
colour per service, and for a job with sidecars SHALL offer a service filter, open on the service that
runs the job's command, with the number of lines hidden per sidecar and a control that shows them.

#### Scenario: A healthy sidecar log
- **WHEN** a Postgres sidecar writes `LOG:  checkpoint starting` to stderr
- **THEN** the line is not red

#### Scenario: An error on either stream
- **WHEN** a line starts `ERROR:` on stdout or stderr
- **THEN** the line is red

#### Scenario: A job with a sidecar
- **WHEN** the page opens a job with a `db` sidecar
- **THEN** it shows only the main service's lines and says how many `db` lines are hidden
- **AND** one click shows them
