## ADDED Requirements

### Requirement: Gate and runner-version startup serialize with Rust verification

A wrq gate or runner-version build SHALL hold the shared tools volume install lock during mise activation and restoration of Rust entries. Activation SHALL NOT auto-install tools. The lock SHALL be released before the recipe or build runs. The gate SHALL use the activated PATH to run TypeSpec without activating mise again. The installer SHALL check the current locked Rust entry after acquiring the lock and log the entry path and lock phase. A verified entry SHALL NOT be reinstalled, and an existing tool that fails verification under the lock SHALL NOT be repaired in place.

#### Scenario: Activation overlaps another installer

- **WHEN** a gate or runner-version build reaches mise activation while an installer verifies Rust in the same namespace
- **THEN** activation waits for the installer to finish before it can rewrite the public Rust entry

#### Scenario: Two gates have already installed their tools

- **WHEN** the first activation temporarily removes a Rust entry and the second activation waits for the lock
- **THEN** the second activation sees the restored entry without reinstalling it

#### Scenario: An installer waits for the lock

- **WHEN** an installer acquires the lock after waiting and finds the previous holder left the Rust entry usable
- **THEN** it verifies the entry and does not reinstall it
