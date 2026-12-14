## ADDED Requirements

### Requirement: Always-on tests pool

The host config SHALL derive its always-on tests pool from `[cpus] general`, with hard CPU quotas. It SHALL refuse `[pools.tests]` and SHALL NOT require a pool declaration to enable an admission switch. A host config with no general CPUs SHALL be valid for model jobs but SHALL refuse `lend_tla_as_pool`, which needs general CPUs to receive borrowers on reclaim.

#### Scenario: General CPUs supply the tests pool

- **WHEN** a config lists general CPUs without a `[pools.tests]` table
- **THEN** the tests pool uses exactly those IDs and applies hard CPU quotas

#### Scenario: Removed table is refused

- **WHEN** a config includes `[pools.tests]`, empty or with keys
- **THEN** loading refuses it and says the tests pool is always on and uses `[cpus] general`

#### Scenario: No general CPUs for reclaim

- **WHEN** a config has no general CPUs and enables `lend_tla_as_pool`
- **THEN** loading refuses it naming the switch and `[cpus] general`

#### Scenario: Existing borrowers still need a reclaim target

- **WHEN** the host has a lent borrower and a reload or restart disables lending and clears the general CPUs
- **THEN** the proposed config is refused and the last accepted reclaim target is retained
