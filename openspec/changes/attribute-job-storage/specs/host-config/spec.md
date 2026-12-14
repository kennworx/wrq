## ADDED Requirements

### Requirement: Map host storage paths

The disk policy SHALL accept an optional `storage_mounts` list of host and container paths, empty by
default. Both paths SHALL be absolute without parent traversal, and neither host nor container path
SHALL be duplicated. Each mapping identifies a host storage path and its runner-visible equivalent;
the operator supplies the mount separately.

#### Scenario: Invalid mapping

- **WHEN** a mapping uses a relative path or duplicates a host or container path
- **THEN** the host config is refused
