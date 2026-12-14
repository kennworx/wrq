## ADDED Requirements

### Requirement: Hosts, history and config
The page SHALL show each host's CPU allocations, lending, free memory and queued jobs' waiting reasons. It SHALL show finished jobs with project, worktree, kind, outcome and time filters, duration and peak memory. It SHALL display the loaded host config and load time read-only.

#### Scenario: Inspect a waiting job
- **WHEN** a user opens hosts and the ledger
- **THEN** the page shows each CPU's job or free status, borrowed CPUs and each queued job's waiting reason

#### Scenario: Find a finished job
- **WHEN** a user filters history
- **THEN** the page shows matching finished jobs with duration and peak memory
