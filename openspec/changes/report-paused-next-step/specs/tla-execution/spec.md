## MODIFIED Requirements

### Requirement: Paused client report
Wait SHALL return immediately with exit 75 for a cap-paused job and a stderr report containing the cap,
probe when available, and resume command. OOM SHALL retain exit 137 and suggest higher resources for TLA.

#### Scenario: Paused wait
- **WHEN** an agent waits for a job paused at its cap
- **THEN** the retained log is replayed and the command exits 75 with resume instructions
