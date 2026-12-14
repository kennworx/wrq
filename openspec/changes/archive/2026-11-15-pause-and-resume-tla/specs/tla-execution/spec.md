## ADDED Requirements
### Requirement: Pause at the running time cap
After its running time cap a TLA supervisor SHALL wait for the next complete checkpoint and
pause without automatically resizing. Settlement SHALL release CPUs and memory and retain the
checkpoint on its host. A completed engine verdict SHALL win over a pending pause.

#### Scenario: Cap reached
- **WHEN** the checker completes its next checkpoint after the cap
- **THEN** it stops, the job pauses, and its final queue probe is reported

### Requirement: Explicit checkpoint recovery
`wrq tla resume <id> [--size S] [--timeout T] [--memory G]` SHALL requeue a resumable job first,
with a fresh attempt identity and a copy of its kept checkpoint on the same host. Failed recovery
SHALL leave the job paused with a reason and preserve the original checkpoint.

#### Scenario: Resume after restart
- **WHEN** a paused job is resumed and the coordinator restarts before admission
- **THEN** the fresh attempt recovers the kept checkpoint without replaying the previous result

#### Scenario: Reboot or OOM
- **WHEN** a TLA attempt dies
- **THEN** a complete checkpoint remains resumable; without one an explicit error or OOM is reported

#### Scenario: Output copy fails
- **WHEN** copying an ended attempt's state out of its container fails
- **THEN** no new checkpoint snapshot is published from that incomplete copy and an earlier kept checkpoint remains intact

#### Scenario: Settlement interrupted by reboot
- **WHEN** a checkpoint was published before reboot interrupted attempt settlement and its copied outputs are lost
- **THEN** settlement recovers the checkpoint and known running time from the snapshot's durable metadata

#### Scenario: Maintenance settles before observation
- **WHEN** runner maintenance publishes a checkpoint before the coordinator observes the ended attempt
- **THEN** the archive sweep retains that current attempt's snapshot until its outcome is observed

#### Scenario: Fresh attempt engine fault
- **WHEN** an engine faults after a checkpoint in an attempt that was not resumed
- **THEN** the outcome remains error with exit 70 and the engine reason in words; a kept checkpoint does not turn it into a pause

### Requirement: Paused client report
Wait SHALL return immediately with exit 75 for a cap-paused job and a stderr line containing the cap,
probe and resume command. OOM SHALL retain exit 137 and suggest higher resources for TLA.

#### Scenario: Paused wait
- **WHEN** an agent waits for a job paused at its cap
- **THEN** the retained log is replayed and the command exits 75 with resume instructions
