## ADDED Requirements

### Requirement: Tools scripts for Forgejo workflow containers

The one-job filtering socket SHALL add a read-only bind of the runner version's `wrq-tools-exec`, `wrq-tools-install` and `wrq-tools-env` at `/opt/wrq/bin` when a container create mounts the shared `wrq-tools` volume at `/opt/wrq/tools`.

#### Scenario: A workflow uses a foreign image

- **WHEN** a create for a foreign image requests the shared tools volume
- **THEN** the socket forwards the create with both mounts and leaves the entrypoint and command unchanged
- **AND** each independent tool-using step can explicitly call `/opt/wrq/bin/wrq-tools-exec`

#### Scenario: The scripts bind cannot be supplied

- **WHEN** wrq cannot prepare the bind or the engine cannot mount it
- **THEN** the operation is refused without a fallback to an unmounted container
