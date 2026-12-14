## MODIFIED Requirements

### Requirement: Forgejo CI settings have defaults

A host config's `forgejo` table SHALL accept a CI priority, a CI cap, a grace period, the runner image, the registration file path and the config directory, and SHALL default each. The default priority SHALL be above the container and TLA defaults. A zero CI cap SHALL be refused. A config written before these fields existed SHALL still read.

#### Scenario: Only the required fields are given

- **WHEN** the `forgejo` table names its scope's inputs (repositories for the `repositories` scope, none for the `instance` scope) and a token file
- **THEN** the priority exceeds the container and TLA defaults and the cap and grace take their defaults

#### Scenario: A zero cap is refused

- **WHEN** the `forgejo` table sets `ci_cap = "0s"`
- **THEN** the config is refused

## ADDED Requirements

### Requirement: Forgejo scope

The `forgejo` table SHALL accept `scope`, `"repositories"` or `"instance"`, defaulting to `"repositories"`. `repositories` SHALL be required for the `repositories` scope and refused for the `instance` scope, an empty list included; each refusal SHALL name the key `forgejo.repositories`. Any other scope SHALL be refused. A config written before `scope` existed SHALL still read.

#### Scenario: Neither scope nor repositories

- **WHEN** the `forgejo` table names neither `scope` nor `repositories`
- **THEN** the config is refused with a message that names `forgejo.repositories`

#### Scenario: Instance scope with a list

- **WHEN** the `forgejo` table sets `scope = "instance"` and `repositories`
- **THEN** the config is refused with a message that names `forgejo.repositories`

#### Scenario: Instance scope alone

- **WHEN** the `forgejo` table sets `scope = "instance"` and no `repositories`
- **THEN** the config reads and polls the whole instance
