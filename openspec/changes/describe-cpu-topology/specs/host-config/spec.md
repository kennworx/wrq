## ADDED Requirements

### Requirement: CPU topology override

The host config MAY provide `cpus.topology`, a list describing each configured CPU's id, core kind, core id and sibling ids. It SHALL cover exactly the TLA and general CPUs; ids SHALL be unique, and sibling lists SHALL include the CPU itself and agree for every member. Siblings SHALL have the same core kind and core id. The override takes precedence over discovered topology. This description SHALL NOT change admission.

#### Scenario: An override is supplied

- **WHEN** a config provides a complete valid topology
- **THEN** the override is used instead of discovered topology and is present in the config response

#### Scenario: Siblings disagree

- **WHEN** an override gives two CPUs different sibling lists for the same core
- **THEN** the config is refused with an error naming `cpus.topology`
