## ADDED Requirements

### Requirement: Publish GitHub main gate evidence

On a push to `main`, the GitHub workflow SHALL post `gate/main` to the configured GitHub statuses API for the full pushed SHA. The workflow SHALL use the job's `GITHUB_TOKEN` with `statuses: write`, without exposing that token as a command-line argument. Publication SHALL use bounded requests and accept only HTTP 201. The Forgejo workflow SHALL remain unchanged.

#### Scenario: The exact pushed commit passes

- **WHEN** the GitHub job starts and the gate passes on the pushed SHA
- **THEN** the workflow posts pending before checkout and success after the gate, both for that SHA with a link to the run

#### Scenario: Checkout or the gate fails

- **WHEN** pending was posted but checkout or the gate fails or times out
- **THEN** the workflow posts failure for the pushed SHA, unless the workflow was cancelled

#### Scenario: GitHub refuses a write

- **WHEN** a status POST returns a response other than HTTP 201
- **THEN** the publishing step fails and names the state and SHA

#### Scenario: The SHA is invalid

- **WHEN** the publisher is given a value that is not a full commit SHA
- **THEN** it fails without making a request
