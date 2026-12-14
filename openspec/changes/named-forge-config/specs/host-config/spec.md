## ADDED Requirements

### Requirement: Named forge tables select a kind

Host TOML SHALL read CI settings only from `[forges.<name>]`. Each table SHALL specify `kind`.
`forgejo` SHALL use Forgejo's existing field validation and defaults. Each configured Forgejo table
SHALL be selected by name for polling. `github` SHALL accept only its own settings and SHALL NOT be
selected for polling. `gitlab` SHALL be refused as not built yet.

#### Scenario: Two Forgejo tables

- **WHEN** two tables have distinct names and `kind = "forgejo"`
- **THEN** both sets of settings are retained independently

#### Scenario: A field is invalid for the kind

- **WHEN** a named Forgejo table sets an unknown field
- **THEN** loading fails naming both the table and the unknown field

#### Scenario: The old section is present

- **WHEN** host TOML includes `[forgejo]`
- **THEN** loading fails with a message naming `[forges.<name>]`

## MODIFIED Requirements

### Requirement: Forgejo CI settings have defaults

A host config's named table of kind `forgejo` SHALL accept a CI priority, a CI cap, a grace period,
the runner image, the registration file path and the config directory, and SHALL default each.
The default priority SHALL be above the container and TLA defaults. A zero CI cap SHALL be refused.
Stored ledger snapshots written before these fields or named tables existed SHALL still read.

#### Scenario: Only the required fields are given

- **WHEN** the named Forgejo table names repositories and a token file
- **THEN** the priority exceeds the container and TLA defaults and the cap and grace take their defaults

#### Scenario: A zero cap is refused

- **WHEN** the named Forgejo table sets `ci_cap = "0s"`
- **THEN** the config is refused
