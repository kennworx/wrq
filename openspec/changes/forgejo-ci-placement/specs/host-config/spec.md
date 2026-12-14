## ADDED Requirements

### Requirement: The Forgejo table names the API address

A host config's `forgejo` table SHALL give `api_url`, the Forgejo API address the poll asks, and SHALL read it without a trailing slash. A table without it SHALL be refused.

#### Scenario: A trailing slash

- **WHEN** `api_url` is `https://forgejo.example/api/v1/`
- **THEN** the configured address is `https://forgejo.example/api/v1`

#### Scenario: The address is missing

- **WHEN** the `forgejo` table names repositories and a token file but no `api_url`
- **THEN** the config is refused

### Requirement: Say where the CI files and the Docker socket are

The `forgejo` table SHALL read `registration_file` and `config_dir` as paths in the filesystem of the process that runs wrq, from which the files are copied into each CI container, and `docker_socket` as the Docker daemon's socket path on the daemon's host, defaulting to `/var/run/docker.sock`.

#### Scenario: Only the required fields are given

- **WHEN** the `forgejo` table sets no `docker_socket`
- **THEN** the socket is `/var/run/docker.sock`
