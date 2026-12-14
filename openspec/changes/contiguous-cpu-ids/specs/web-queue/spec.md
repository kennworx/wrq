## MODIFIED Requirements

### Requirement: Hosts, history and config
The page SHALL show each host's CPU allocations, lending, free memory and queued jobs' waiting reasons. A job whose CPUs fill several rows SHALL show on each row only what that row holds ("4 CPUs here") and, on its first row, the whole job ("of 8 CPUs 30.0 GiB, ids 6–9, 16, 19–20, 22"); a job whose ids are not one run of consecutive ids SHALL carry a "split" badge. It SHALL show finished jobs with project, worktree, kind, outcome and time filters, duration and peak memory. It SHALL display the loaded host config and load time read-only.

#### Scenario: Inspect a waiting job
- **WHEN** a user opens hosts and the ledger
- **THEN** the page shows each CPU's job or free status, borrowed CPUs and each queued job's waiting reason

#### Scenario: A split job reads as one job
- **WHEN** one 8-CPU job holds ids 6 to 9, 16, 19 to 20 and 22
- **THEN** its four rows each say what they hold, the first adds "of 8 CPUs 30.0 GiB, ids 6–9, 16, 19–20, 22", and each carries the "split" badge

#### Scenario: Find a finished job
- **WHEN** a user filters history
- **THEN** the page shows matching finished jobs with duration and peak memory
