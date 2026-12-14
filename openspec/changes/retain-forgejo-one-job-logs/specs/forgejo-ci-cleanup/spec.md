## ADDED Requirements

### Requirement: Retain the one-job log before cleanup

wrq SHALL drain and store the one-job container's log within the existing capture bounds before removing that container. It SHALL NOT read Docker logs of Forgejo-owned task containers. Forgejo remains the source of complete workflow output.

#### Scenario: Forgejo removes a task container after inspection

- **WHEN** Forgejo removes a task container between wrq's inspection and log capture
- **THEN** wrq retains the one-job log before its own cleanup and records no log capture failure for the task container

#### Scenario: The one-job container is already missing during capture

- **WHEN** the engine returns a persistent HTTP 404 while reading the one-job container's log
- **THEN** the capture diagnostic names the container and says it was removed before its log was read, without deciding the attempt outcome
