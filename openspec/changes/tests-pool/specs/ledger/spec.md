## ADDED Requirements

### Requirement: Container jobs share the tests pool

The tests pool SHALL always be the host's general CPUs. By default it admits container jobs up to its capacity by declared CPUs; jobs hold shares, not exclusive general IDs. A frozen job's share is free while it is frozen and is taken again at unfreeze only if it fits. With neither exclusive TLA borrowing nor the lent pool enabled, a container job that declares more CPUs than the pool SHALL be refused at submission. A TLA or Quint job SHALL NOT take a tests-pool CPU.

#### Scenario: Two 8-CPU tests fill a 16-CPU pool

- **WHEN** two container jobs declare 8 CPUs each and a third declares 1
- **THEN** the first two are admitted with no CPU ids and the third waits for the tests pool

#### Scenario: More than the pool

- **WHEN** a container job declares 17 CPUs, the tests pool has 16, and both exclusive TLA borrowing and the lent pool are disabled
- **THEN** it is refused at submission although TLA-affined CPUs are idle

#### Scenario: A TLA job does not borrow a pool CPU

- **WHEN** a TLA job's size needs more CPUs than the TLA-affined ones and its size may borrow
- **THEN** it is refused or waits; it is never placed on a pool CPU
