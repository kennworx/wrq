## ADDED Requirements

### Requirement: Named GitHub forge configuration

A named `github` table SHALL require either a nonempty `repositories` list or an `organization`, and
either an absolute `token_file` or positive `app_id` and `installation_id` with an absolute
`app_key_file`. Inline credentials SHALL be refused. The optional `api_url` SHALL be an HTTP(S)
base URL without embedded credentials, query or fragment, defaulting to `https://api.github.com`.
The table SHALL require `job_label` and the runner `image`, and accept `cpu_values`,
`memory_values_gib`, `default_cpus`, `default_memory_gib`, `network`, `extra_hosts`, `ca_file`,
`valid_volumes`, `ci_cap`, `grace` and `freeze_cap_secs`.

#### Scenario: Two named GitHub forges

- **WHEN** a host config sets two valid GitHub tables with distinct names
- **THEN** the host retains both sets of settings separately
- **AND** repeating a table name in the same host config is refused

#### Scenario: A key from another kind or an inline credential

- **WHEN** a GitHub table sets `registration_file`, `token` or another unsupported key
- **THEN** loading fails with a diagnostic naming the table, the key and the kind without printing the value

#### Scenario: A host starts with a GitHub table

- **WHEN** a host with a valid GitHub table starts, even if the credential file is absent
- **THEN** the host view reports that forge name as `github: configured, polling not built`
- **AND** wrq does not read the credential, poll GitHub or launch a GitHub job

#### Scenario: GitHub tables coexist with named Forgejo polling

- **WHEN** a host contains both kinds, or a GitHub-only host precedes a Forgejo host in a pool
- **THEN** only Forgejo tables affect Forgejo polling, host selection and legacy job freeze caps
