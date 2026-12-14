## ADDED Requirements
### Requirement: Workers on the job page
A TLA or Quint job's page SHALL show its engine workers next to its CPUs ("workers 4 of 12 CPUs"), and a queued resume from a TLC checkpoint SHALL show the checkpoint's CPUs. The resume form of a paused job whose checkpoint TLC wrote SHALL offer no size and say that it continues with the checkpoint's workers; for tlx it SHALL say that the run has one worker per CPU of the size.

#### Scenario: Paused TLC job
- **WHEN** a user opens the resume form of a TLC job checkpointed with 4 workers
- **THEN** it offers timeout and memory, no size, and reads "Continues with 4 workers: TLC recovers only with the threads that wrote its checkpoint"
