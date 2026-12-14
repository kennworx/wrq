## MODIFIED Requirements

### Requirement: Discover waiting CI jobs

The coordinator SHALL be able to query the waiting-jobs endpoint of its configured scope: for the `repositories` scope, once for each repository in host configuration; for the `instance` scope, the admin route once. It SHALL return only waiting jobs whose handles have not already been seen, each handle at most once per polling pass.

#### Scenario: A waiting job appears twice

- **WHEN** a Forgejo response contains the same waiting handle twice
- **THEN** the poll returns that handle once

#### Scenario: A response contains a running job

- **WHEN** Forgejo reports a running job
- **THEN** the poll does not return it

#### Scenario: Forgejo lookup fails

- **WHEN** a repository lookup fails or its response is malformed
- **THEN** the poll reports an error and does not return a partial result

### Requirement: Configure the polling interval

Host configuration SHALL specify the scope's inputs (the repositories for the `repositories` scope, none for the `instance` scope) and the token file path and SHALL default the polling interval to two seconds. A zero interval SHALL be refused.

#### Scenario: Interval is omitted

- **WHEN** a host config specifies Forgejo repositories, or the `instance` scope, and a token file without an interval
- **THEN** the configured interval is two seconds

## ADDED Requirements

### Requirement: Poll the whole instance

With `scope = "instance"` the poll SHALL ask `GET /admin/actions/runners/jobs` once per interval with the token file's token, whatever repositories exist, and SHALL queue a job of any repository. A job's source SHALL be `repo-<repository id>` from the job record. The one-job's command, generated config and size labels SHALL be the same as for a listed repository.

#### Scenario: A job of an unlisted repository

- **WHEN** the admin route lists a waiting job of a repository that no config names
- **THEN** the job is queued as a CI job whose source is `repo-<id>` of that repository

#### Scenario: The repositories scope is unchanged

- **WHEN** `scope` is omitted
- **THEN** the poll asks each listed repository's route and never the admin route
