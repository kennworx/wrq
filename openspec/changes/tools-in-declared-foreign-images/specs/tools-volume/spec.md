## ADDED Requirements

### Requirement: Shared tools in a declared foreign image

A container job that selects a declared base image SHALL be able to opt into the existing tools volume with `tools = true`. The runner SHALL check the exact image ID and use that ID to start the main service. If the scripts are not bundled, the runner SHALL mount its version of `wrq-tools-exec`, `wrq-tools-install` and `wrq-tools-env` read-only at `/opt/wrq/bin` on that service. The service SHALL explicitly set `/opt/wrq/bin/wrq-tools-exec` as its entrypoint and supply a command. Namespace selection SHALL be unchanged. This does not apply to Forgejo workflow containers.

#### Scenario: Foreign image has the prerequisites

- **WHEN** a declared foreign image has the required utilities and its main service uses the explicit entry
- **THEN** the runner starts that exact image with the read-only scripts mount and the existing tools volume

#### Scenario: Missing prerequisite

- **WHEN** a declared foreign image lacks a required tool, such as `python3`
- **THEN** start is refused with a diagnostic naming the missing prerequisite

#### Scenario: Start refuses before launch

- **WHEN** the placed runner answers the start request with a confirmed refusal before launch
- **THEN** the reservation is released and the refusal is reported
- **AND** an absence report from a later poll is not itself proof of refusal
- **AND** if the refusal arrives after host-loss expiry, it releases the hold without changing the terminal outcome

#### Scenario: Unanswered probe removal

- **WHEN** the runner cannot confirm removal of the exact prerequisite probe container
- **THEN** the admitted CPU reservation is retained until launch settlement is proved

#### Scenario: Scripts already bundled

- **WHEN** the declared image already carries the generic image's scripts
- **THEN** its entry is unchanged and no runner scripts mount is added
