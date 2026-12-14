## ADDED Requirements

### Requirement: Reload the host config

The client SHALL implement `reload`, which asks the runner to read its host config file again and prints `host config reloaded` when it has. A refusal SHALL print the runner's reason and exit 64.

#### Scenario: A reload with a running job

- **WHEN** a job runs, the config file is edited to add a CPU, and `wrq reload` is run
- **THEN** the command succeeds, the running job's container is unchanged, and a waiting job is admitted to the new CPU

#### Scenario: A refused reload

- **WHEN** the config file does not parse
- **THEN** `wrq reload` exits 64 with the parse error and the line, and the runner keeps its config
