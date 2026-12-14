## ADDED Requirements

### Requirement: Scheduled runner update discovery
The combined coordinator and runner SHALL check the configured Forgejo branch off its queue loop, without submitting or applying a build. The check interval SHALL default to ten minutes. A host with no update repository configured SHALL not check.

#### Scenario: Matching head
- **WHEN** the branch head is the running version's full commit
- **THEN** the check reports `up to date`

#### Scenario: Unknown running commit
- **WHEN** the running version has no full commit recorded in its version name
- **THEN** the check reports `check failed: current runner commit is unknown`, even if the Forge has another head

#### Scenario: Delayed Forge
- **WHEN** the Forge delays a reply
- **THEN** the combined service can admit a queued job, report status, and renew a foreground lease without waiting for the Forge

### Requirement: Explicit gate evidence
For a different branch head, the coordinator SHALL report the commit and classify only its configured status context (default `gate/main`). Each status response SHALL name that exact commit before its contexts can be read. The search SHALL be bounded to four pages. `success` is green, `failure` or `error` is red, and `pending` is pending. Missing, unrecognized, ambiguous or unreadable evidence SHALL be unknown. A request that cannot determine the branch head SHALL report `check failed` instead.

#### Scenario: Unrelated combined success
- **WHEN** the Forge reports combined success but has no matching gate context
- **THEN** the check reports `gate unknown`

#### Scenario: Named gate succeeded
- **WHEN** the checked commit has a successful status in the configured context
- **THEN** the check reports `gate green`
