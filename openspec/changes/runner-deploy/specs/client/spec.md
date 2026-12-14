## ADDED Requirements

### Requirement: Ask the runner which version it runs

`wrq version --runner` SHALL ask the runner and print `runner <version> (protocol <n>)`, the version being the directory name of the version it switched to, else the crate version of the build in its image, and say on stderr that the runner is recovering while it is. It SHALL not combine with `--check`.

#### Scenario: A switched runner

- **WHEN** the runner has switched to `0.1.0-1763500000` and `wrq version --runner` is run
- **THEN** it prints `runner 0.1.0-1763500000 (protocol <n>)`
