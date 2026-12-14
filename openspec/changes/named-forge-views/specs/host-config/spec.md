## ADDED Requirements

### Requirement: Operators can distinguish named CI forges

Job detail SHALL show a CI job's forge name when known. With multiple forges
configured on the CI host, job summaries in the CLI and Hosts SHALL identify
the forge, and Stats SHALL group finished CI jobs by forge. The server SHALL
make new API fields optional.

#### Scenario: Separate CI jobs from forges of the same kind

- **WHEN** two configured forges supply CI jobs with the same repository id
- **THEN** the summaries show the jobs' forge names and Stats do not use the
  repository metadata of one forge for the other

#### Scenario: One configured forge

- **WHEN** the host has one configured forge
- **THEN** the job detail shows its established name and the summaries and
  Stats retain the single-forge presentation

#### Scenario: Repository acceptance refusal

- **WHEN** a host refuses a named CI job by its repository accept list
- **THEN** the refusal names the forge alongside the repository, without
  changing the matching rule
