## ADDED Requirements

### Requirement: Recorded runner usage views

Stats SHALL offer an optional runner usage section with process CPU, CPU by thread group, unassigned
CPU and top endpoints by handler CPU for the last hour and day, independent of job filters. The
version response SHALL offer the latest stored usage minute as an optional field.

#### Scenario: A client reads recorded runner usage

- **WHEN** a complete minute is available
- **THEN** `wrq status --runner` shows its process, thread group and route figures and the age of the minute
- **AND** a previous client can read the response, ignoring that field

#### Scenario: A client reads Stats from an older coordinator

- **WHEN** the response has no runner usage section
- **THEN** clients accept the Stats response and the page omits the section
