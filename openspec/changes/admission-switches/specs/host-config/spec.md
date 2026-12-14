## ADDED Requirements

### Requirement: Admission switch configuration

The host config SHALL accept `admit_by_history.cpu`, `admit_by_history.memory`, `lend_tla_as_pool` and `freeze_on_overload`, each defaulting to false. Missing fields in older snapshots SHALL default to false. These switches use the always-on tests pool rather than a separate pool declaration.

#### Scenario: Enabled with general CPUs

- **WHEN** any switch is enabled in a config with general CPUs and no `[pools.tests]` table
- **THEN** the host config loads and retains that switch

#### Scenario: Existing config and snapshot

- **WHEN** an existing host config or snapshot omits the switches
- **THEN** all four default to false
