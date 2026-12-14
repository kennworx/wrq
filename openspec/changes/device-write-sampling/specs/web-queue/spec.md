## ADDED Requirements

### Requirement: Live job writes on the Jobs page

The Jobs page SHALL show the sampled live attempt writes for running jobs and the final job total for ended jobs, distinguishing unknown from zero.

#### Scenario: A running job has written data

- **WHEN** its live usage reports 100 MiB written
- **THEN** its row and detail SHALL show `written 100 MiB`

### Requirement: Host device writes on the Hosts page

The Hosts page SHALL show the server's device write summary next to CPU topology, and mark a warning alert without deriving the level on the page. An unknown daily total SHALL remain neutral.

#### Scenario: Writes exceed the threshold

- **WHEN** the host view reports warning level
- **THEN** the page SHALL show the server summary and an alert
