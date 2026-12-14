## ADDED Requirements

### Requirement: Forgejo task conclusion settles the CI Job

After the one-job container exits and cleanup succeeds, wrq SHALL read the repository's Forgejo tasks API with the existing Forgejo CI credential, matching the task ID from the one-job log. It SHALL do so outside the coordinator loop, without retaining the cleaned attempt's reservation. It SHALL make at most three reads, five seconds apart on retry. A matching `success`, `failure`, or `cancelled` SHALL settle the Job as `passed`, `failed`, or `cancelled` respectively. Without a readable supported terminal conclusion the Job SHALL end `error` with a reason. wrq SHALL retain the one-job exit code independently and show it alongside the Forgejo result or lookup failure in the Job note.

#### Scenario: Process exit zero does not mask task failure

- **WHEN** one-job exits zero and the matching Forgejo task concluded `failure`
- **THEN** the wrq Job ends `failed`, names the task failure, and retains exit zero as the one-job exit

#### Scenario: Task success wins over process failure

- **WHEN** one-job exits nonzero and the matching Forgejo task concluded `success`
- **THEN** the wrq Job ends `passed` and notes both the success and the nonzero one-job exit

#### Scenario: Log eviction before recovery

- **WHEN** the runner evicts the one-job log after capturing its task identity, before the coordinator settles the Job
- **THEN** the coordinator SHALL still look up the stored task identity and use the matching conclusion

#### Scenario: Conclusion cannot be read

- **WHEN** the task ID is missing or the reads do not yield its supported terminal conclusion
- **THEN** the wrq Job ends `error`, not `passed`, with the reason

#### Scenario: A delayed task read does not block coordination

- **WHEN** a cleaned attempt is awaiting its Forgejo conclusion
- **THEN** the coordinator can renew a foreground lease and admit a waiting Job using the released resources
