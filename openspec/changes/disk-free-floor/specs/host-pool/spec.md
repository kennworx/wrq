## ADDED Requirements

### Requirement: Report free disk space

A runner SHALL give the free space of the filesystem that holds its attempt directories, and of the
Docker root when it can see it as a path, in its `runner-info` reply. The coordinator SHALL record it
in the host's ledger on each reply, and SHALL place no job on a host whose ledger reports a
filesystem under its floor, while it places jobs on other hosts that have room.

#### Scenario: One host is short

- **WHEN** one of two hosts reports 10 GiB free of 100 GiB and a job is queued
- **THEN** the job is placed on the other host, and when both are short it waits `disk space on <host>`
