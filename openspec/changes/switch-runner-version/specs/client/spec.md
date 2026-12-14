## ADDED Requirements

### Requirement: Reload says when the runner switches version

When the runner answers `reload` with the version it is switching to, the client SHALL print `host config reloaded; switching to version <version>` and exit 0. Without one it SHALL print `host config reloaded`.

#### Scenario: A reload that switches

- **WHEN** the volume holds a newer version and `wrq reload` is run
- **THEN** it prints `host config reloaded; switching to version <version>` and exits 0

#### Scenario: A reload with nothing newer

- **WHEN** the volume holds no newer version
- **THEN** `wrq reload` prints `host config reloaded`
