## ADDED Requirements

### Requirement: The unit may mount Podman secrets

`just runner-up` SHALL add a private mount (`/run/secrets/<name>`, mode 0600) to the runner's unit for each Podman secret named in `WRQ_RUNNER_SECRETS`, and none when the variable is empty. A name outside letters, digits, `_`, `.` and `-` SHALL be refused before anything is created on the Docker host.

#### Scenario: Two secrets are named

- **WHEN** `WRQ_RUNNER_SECRETS` is `wrq-forgejo-token wrq-forgejo-registration`
- **THEN** the unit's container section has a `Secret=<name>,type=mount,mode=0600` line for each

#### Scenario: A bad name

- **WHEN** a name contains a comma
- **THEN** the script refuses and makes no Docker call
