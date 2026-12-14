## ADDED Requirements

### Requirement: Attribute Docker-managed storage

With exactly one guarded filesystem, the runner SHALL attribute Docker-managed storage to it without
resolving a path, assuming the Docker storage is on that filesystem. With several guarded
filesystems it SHALL attribute storage only from a configured host path mapping resolved to a
canonical, accessible runner path without symlinks, against a complete observed mount table including unguarded
mounts. The most specific matching mount decides the filesystem; an unguarded mount, missing mapping,
inaccessible path or absent guarded filesystem yields unknown attribution.

#### Scenario: One guarded filesystem

- **WHEN** one guarded filesystem is reported and a Docker-managed path is unavailable
- **THEN** the storage is attributed to that filesystem

#### Scenario: Mapped path contains a symlink

- **WHEN** a mapped path traverses a symlink, whether absolute or relative
- **THEN** its attribution is unknown because the runner and host namespaces can resolve it differently

#### Scenario: Path reaches a nested filesystem

- **WHEN** a mapped path without symlinks reaches a nested guarded mount
- **THEN** the storage is attributed to that nested mount, not its parent

#### Scenario: Mapping cannot be resolved

- **WHEN** several guarded filesystems exist and a mapped path is missing or inaccessible
- **THEN** the storage attribution is unknown

#### Scenario: Nested unguarded mount

- **WHEN** the resolved path is on an unguarded nested mount
- **THEN** the storage attribution is unknown
