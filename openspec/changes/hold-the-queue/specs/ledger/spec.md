## ADDED Requirements

### Requirement: The whole queue can be held

A ledger with a hold of the whole queue SHALL admit no job. Jobs SHALL still be accepted and queued
in their usual order, running and frozen jobs SHALL be untouched, and a frozen job asked to run again
SHALL still do so. The hold SHALL be part of the stored ledger. Releasing a queue that is not held SHALL
change nothing.

#### Scenario: Nothing starts while held
- **WHEN** the queue is held and a job is submitted
- **THEN** it is queued in its place, no admission happens, and the running jobs are unchanged
- **AND** after the release the waiting jobs are admitted in the same order
