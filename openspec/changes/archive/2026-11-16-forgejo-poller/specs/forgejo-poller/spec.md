## ADDED Requirements

### Requirement: Discover waiting CI jobs

The coordinator SHALL be able to query the waiting-jobs endpoint for each repository in host configuration and return only waiting jobs whose handles have not already been seen. It SHALL return each handle at most once per polling pass.

#### Scenario: A waiting job appears twice

- **WHEN** a Forgejo response contains the same waiting handle twice
- **THEN** the poll returns that handle once

#### Scenario: A response contains a running job

- **WHEN** Forgejo reports a running job
- **THEN** the poll does not return it

#### Scenario: Forgejo lookup fails

- **WHEN** a repository lookup fails or its response is malformed
- **THEN** the poll reports an error and does not return a partial result

### Requirement: Protect the lookup token

The lookup SHALL read its token from a regular host file with mode 600 and SHALL omit the token from diagnostics.

#### Scenario: Token file has broader permissions

- **WHEN** the token file has a mode other than 600
- **THEN** the lookup fails before making a request

### Requirement: Configure the polling interval

Host configuration SHALL specify repositories and the token file path and SHALL default the polling interval to two seconds. A zero interval SHALL be refused.

#### Scenario: Interval is omitted

- **WHEN** a host config specifies Forgejo repositories and a token file without an interval
- **THEN** the configured interval is two seconds
