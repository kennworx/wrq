## ADDED Requirements

### Requirement: The task containers mount the tools volume

The generated one-job config SHALL put the tools volume's mount and size cap in `container.options` beside the limits, labels, hosts and CA, so every job, service and docker-action container of a task mounts it, and SHALL add the tools volume to `valid_volumes` alongside the CA and configured entries. The runner SHALL create the volume with its labels before the one-job starts.

#### Scenario: Generated options

- **WHEN** the config is generated for a task
- **THEN** its options contain the volume mount and cap, and `valid_volumes` contains the tools volume alongside the CA and configured entries
