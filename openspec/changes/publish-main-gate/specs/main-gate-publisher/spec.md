## ADDED Requirements

### Requirement: Publish exact-commit gate evidence

A push to `main` SHALL trigger the full project gate through wrq at its lowest priority. The Actions job SHALL post `gate/main` as pending with a bounded request in its first step, before checkout. All writes SHALL target the pushed SHA and use a repository-scoped operator credential. Success SHALL require that the gate ran and passed on that exact commit.

#### Scenario: A head is queued for admission

- **WHEN** the Actions job has not started because it awaits wrq admission
- **THEN** the workflow has not posted a status and the update check treats the missing context as unknown, not green

#### Scenario: A merged head passes

- **WHEN** the workflow starts for a push to `main` and the gate passes on the pushed SHA
- **THEN** Forgejo receives pending and then success for that SHA only

#### Scenario: A gate fails

- **WHEN** the gate fails after pending was published
- **THEN** Forgejo receives failure for the pushed SHA, not success

#### Scenario: Checkout fails or a step exceeds its deadline

- **WHEN** checkout fails, or checkout or the gate command exceeds its deadline
- **THEN** the workflow posts failure for the pushed SHA while the job is still running

#### Scenario: A newer main head supersedes a run

- **WHEN** a newer push to `main` arrives while the previous workflow is queued or running
- **THEN** Forgejo cancels the previous run and schedules the new one
- **AND** no result of the superseded run is copied to the new head

### Requirement: Defer runner update switches while Forgejo one-jobs are active

The runner update apply path SHALL refuse a switch while a Forgejo one-job is running or stopping. Automatic apply SHALL treat this as a busy condition, not as an update failure. The production automatic-update switch SHALL remain disabled until the publisher has recorded evidence on ten consecutive merged heads and the owner enables it.

#### Scenario: An automatic candidate is ready during Forgejo CI

- **WHEN** a staged candidate would otherwise be applied while a Forgejo one-job is running or stopping
- **THEN** the runner leaves the candidate staged and does not count the deferral as a failed update
