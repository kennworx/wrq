## ADDED Requirements

### Requirement: The tools volume has a size cap

A host config's `tools` table SHALL accept `max_size`, defaulting to 40 GiB, the cap on the tools volume checked by the install script. A zero or unparsable size SHALL be refused. A config without the table SHALL still read.

#### Scenario: No table

- **WHEN** the config has no `tools` table
- **THEN** the cap is 40 GiB

#### Scenario: A zero cap

- **WHEN** the table sets `max_size = "0"`
- **THEN** the config is refused
