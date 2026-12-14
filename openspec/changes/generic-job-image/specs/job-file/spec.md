## ADDED Requirements

### Requirement: A container job may ask for the tools volume

A container job MAY declare `tools = true`, which mounts the host's tools volume into every started service at the path wrq defines. The default is false. Any other value, and the field on a TLA or Quint job, SHALL be refused. A job file SHALL NOT name the volume.

#### Scenario: A job asks for the tools

- **WHEN** a job declares `tools = true`
- **THEN** the parsed job carries it and its compose override mounts the volume

#### Scenario: A wrong value

- **WHEN** a job declares `tools = "yes"`
- **THEN** the file is refused, naming the field
