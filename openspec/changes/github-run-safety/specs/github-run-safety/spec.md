## ADDED Requirements

### Requirement: GitHub launch eligibility
The system SHALL consider a polled GitHub run eligible only if it is a `push`, its head repository ID and name match the run repository and its head is not a fork, and its event, forge-authenticated actor and branch exactly match explicit entries in the selected pool host's accept list. The run attempt number SHALL be known and positive. For a rerun, the authenticated initiator (`triggering_actor`) SHALL also match the actor list. A first attempt with conflicting actor metadata SHALL be refused. Other configured accept-list fields SHALL also apply. No accept list, absent required metadata, fork pull requests and `pull_request_target` SHALL be refused. Host capacity and runner labels SHALL NOT override refusal.

#### Scenario: The run is retried between API reads
- **WHEN** the run list reports one attempt and a different attempt exists at the same run ID and commit
- **THEN** the poll queries only jobs of the observed attempt, rejects pagination links leaving it and refuses any explicit job-attempt mismatch

#### Scenario: Refusals remain visible without reaching intake
- **WHEN** the same refused run is observed in a fresh response or an ETag-cached response
- **THEN** structured discovery and `wrq github check` give the refusal reason and the forge-neutral poll does not offer the job for launch

#### Scenario: No host accept list for the check
- **WHEN** an operator checks queued jobs without a pool host accept list
- **THEN** the check lists the jobs as refused with the reason `no accept list` and starts nothing

### Requirement: Host runner workflow triggers
The workflow lint SHALL check `.github/workflows/` and `.forgejo/workflows/` for jobs targeting `wrq-ci`. It SHALL forbid `pull_request_target` and require `# wrq-ci-allow-pull-request: !<reviewed MR number>` on the first line for a `pull_request` trigger. The same rules SHALL apply to callers of reusable workflows because the caller cannot establish runner labels. The comment SHALL NOT grant launch eligibility.

#### Scenario: Target pull request event even with an allow comment
- **WHEN** a workflow targeting `wrq-ci` declares `pull_request_target` and has a reviewed pull request allow comment
- **THEN** the lint rejects the workflow
