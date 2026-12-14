# forgejo-poller Specification

## Purpose
Let the coordinator discover waiting Forgejo CI jobs and offer them to the queue for execution. Polling avoids returning the same waiting job more than once in a pass.
## Requirements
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

### Requirement: Resolve Forgejo job source

A placed Forgejo CI job SHALL keep the workflow job's name, not the names of its individual
steps. The owner's requested "step name" means Forgejo's workflow job name. It SHALL retain the
forge, repository id, run id, resolved project, the first eight commit characters, repository run
number, ref, run URL and title. Missing metadata SHALL use `repo-<id>` for the project until a
repository lookup or a one-job log message in the first 64 output records supplies an `owner/name`.
The log fallback SHALL accept bare and logrus messages from the one-job service, ignore markers,
require bounded ASCII-safe repository names, and never override a successful lookup. It SHALL stop
searching once a name is found or the bound is reached. Lookups SHALL be retried independently of placement while the job has not ended. Successful repository and run lookups SHALL be cached.
The handle-derived job id and cleanup identity SHALL remain unchanged.

#### Scenario: Metadata is temporarily unavailable

- **WHEN** repository lookup fails for a waiting job
- **THEN** the job is placed with the fallback project and a later lookup retries

#### Scenario: Repository lookup lacks permission

- **WHEN** the one-job starts and an early log message names `owner/name`
- **THEN** its source project uses that name without repository token access, unless lookup has already resolved it

### Requirement: Cancel queued jobs no longer waiting

A complete poll SHALL cancel queued CI jobs whose recorded handles are absent from the unfiltered waiting list, without changing running jobs. A failed poll, a response with 50 or more records, or a poll whose config or credentials changed SHALL cancel nothing and SHALL NOT expire handles. A response with 50 or more records SHALL still place its listed waiting jobs. The registration is checked as well as the API token so a poll made for one runner registration is not applied after it changes.

#### Scenario: A waiting job changes labels

- **WHEN** its handle remains in the waiting list but no longer matches the configured job label
- **THEN** its queued job remains queued

#### Scenario: A waiting job disappears

- **WHEN** its handle is absent from a complete poll
- **THEN** its queued job is cancelled and removed from the queue

### Requirement: Retain recorded handles

The coordinator SHALL record each placed handle durably with its job. A complete poll SHALL forget
handles not seen waiting for ten minutes. An unchanged poll SHALL refresh seen handles in memory
without saving; a poll that changes durable state SHALL save once with the refreshed times. On each
coordinator restart every recorded handle SHALL receive a fresh ten-minute grace, even if it was
already absent; repeated restarts can extend that grace again.

#### Scenario: Restart before a handle's refresh is saved

- **GIVEN** a recorded handle was seen waiting but its refresh was not saved
- **WHEN** the coordinator restarts
- **THEN** the handle is retained for at least ten minutes from that restart

#### Scenario: Restart extends an absent handle's grace

- **GIVEN** a recorded handle is absent from the waiting list
- **WHEN** the coordinator restarts, including after a previous restart
- **THEN** the handle receives a fresh ten-minute grace from that restart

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

### Requirement: Recover a queued job withdrawn on omission

When a later poll lists a waiting handle again, the coordinator SHALL allow a Job cancelled solely by a complete omission before admission to requeue at its original id, subject to normal intake rules. Eligibility SHALL survive restart, handle expiry while the Job is retained, and Job eviction while its handle is recorded. Explicit cancellations and jobs that reached admission SHALL NOT be eligible for this recovery.

#### Scenario: A stale poll omits a waiting handle

- **WHEN** a complete poll omits a queued handle and a later poll lists it as waiting
- **THEN** wrq can requeue the withdrawn Job without creating a second Job for the handle

#### Scenario: A manually cancelled job is listed again

- **WHEN** Forgejo lists an explicitly cancelled handle as waiting
- **THEN** it does not requeue the cancelled Job
