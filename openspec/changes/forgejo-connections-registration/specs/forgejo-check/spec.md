## ADDED Requirements

### Requirement: Check the Forgejo secrets without a job

`wrq forgejo check` SHALL read the host config's token file and registration file as the poll and the one-job do, say which format the registration is and which instance and runner uuid it names, call the admin waiting-jobs route with the token and say `ok` or the exact Forgejo error (the HTTP status with Forgejo's message, or the transport fault such as TLS). It SHALL print no token, and exit 0 only when both checks pass.

#### Scenario: Both secrets are good

- **WHEN** the registration reads and Forgejo accepts the token
- **THEN** the output names the format, instance and uuid and says `ok`, and the exit code is 0

#### Scenario: Forgejo refuses the token

- **WHEN** Forgejo answers 401 with a message
- **THEN** the output shows the status and the message, and the exit code is 1

#### Scenario: The registration is malformed

- **WHEN** the registration file is neither format
- **THEN** the output names the fault and its line, the token is still checked, and the exit code is 1
