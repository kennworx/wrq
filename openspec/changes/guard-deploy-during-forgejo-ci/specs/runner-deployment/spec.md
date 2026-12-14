## ADDED Requirements

### Requirement: Guard live deploy during active Forgejo one-jobs

The live deploy script SHALL check the target coordinator for running or stopping Forgejo one-jobs before publishing a version.

#### Scenario: Forgejo one-jobs are active

- **WHEN** the target coordinator reports running or stopping Forgejo one-jobs
- **THEN** deploy names the active jobs and refuses to publish or switch the version unless the operator supplies `--force`

#### Scenario: The check is unavailable

- **WHEN** deploy cannot obtain a usable job list from the target coordinator
- **THEN** deploy refuses before publishing unless the operator supplies `--force`
