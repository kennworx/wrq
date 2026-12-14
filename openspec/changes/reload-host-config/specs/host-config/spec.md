## ADDED Requirements

### Requirement: A running service reads the host config again

A running service SHALL read its host config file again on `wrq reload` and on SIGHUP. A valid file SHALL replace the ledger's copy and apply to the jobs admitted afterwards; a running job SHALL keep the CPUs and memory it was admitted with. A file that does not parse, or breaks a rule of the host config, SHALL be refused with its reason (TOML's line, or the rule's key or CPU id), and the running config SHALL stay.

#### Scenario: A new CPU list reaches a waiting job

- **WHEN** one general CPU is busy with a running job, a second job waits, and the file now lists a second general CPU
- **THEN** after a reload the waiting job is admitted to the new CPU and the first job keeps its own

#### Scenario: A bad file changes nothing

- **WHEN** the file has a TOML error on line 4 and a reload is asked for
- **THEN** the reload is refused with a reason naming line 4, and the ledger keeps the config it had

#### Scenario: A rule broken is named

- **WHEN** the file lists CPU 0 in both lists
- **THEN** the reload is refused with an error naming CPU 0, and the running config stays

#### Scenario: A hangup with a bad file

- **WHEN** the service receives SIGHUP and the file is refused
- **THEN** it logs the reason and goes on serving with the config it had
