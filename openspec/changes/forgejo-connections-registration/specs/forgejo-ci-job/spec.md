## MODIFIED Requirements

### Requirement: Keep secrets out of the request

The request SHALL name the registration file by path only. No secret value SHALL appear in the request, its Debug output or any error. The one-job config SHALL hold no secret value either, except the runner token of a registration in the connections format, which the runner can read only from its config: that config SHALL be written as a file with mode 600, be copied to the container only, be removed once the container has it, and the token SHALL appear in no log line, argument list, environment variable or Docker call.

#### Scenario: A registration file holds a secret

- **WHEN** a request is built for a registration file that contains a secret value
- **THEN** the request, its Debug output and its config for a `.runner` registration do not contain that value

#### Scenario: A connections registration is started

- **WHEN** a one-job starts from a registration in the connections format
- **THEN** no Docker call, argument or log line contains its token
- **AND** its config file is gone once the container has been created

## ADDED Requirements

### Requirement: Accept both registration formats

The coordinator SHALL detect the format of the registration file: JSON is the `.runner` file of `forgejo-runner register`, and is copied into the container as `/data/.runner`; YAML is the connections format (`server.connections` with one connection of `url`, `uuid` and `token`), and is merged into the generated config as its only connection, with `labels` that name the host's `job_label` and its CPU and memory profiles on the host's `job_image`, and is not copied as `.runner` (the runner refuses both). A file that is neither SHALL be refused with the line of the fault, and no error SHALL contain a value of the file.

#### Scenario: A connections registration

- **WHEN** the registration is `server.connections.forgejo` with a url, a uuid and a token
- **THEN** the generated config has that connection and the labels, and the container is given the config only

#### Scenario: A `.runner` registration

- **WHEN** the registration is the `.runner` JSON
- **THEN** the generated config has no connection and the container is given the config and the registration as `/data/.runner`

#### Scenario: A malformed registration

- **WHEN** the registration is not valid YAML or JSON, or lacks the url, uuid or token
- **THEN** the job is not started, and the error names the line or the key and shows no value
