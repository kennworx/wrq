## ADDED Requirements

### Requirement: Next action for system pauses

The Paused and At its cap cards and the job detail SHALL show the next-step lines supplied by the job view in order. For `cap`, `interrupted` and `resume_failed` these lines come from the same report as the CLI: what happened, who acts (the job owner and submitting worktree), the next command or commands, and what happens without action. The page SHALL keep the Resume form for a cap stop or interruption. After a failed resume the page SHALL offer Cancel but no Resume form, even if an older coordinator does not send the report.

#### Scenario: Failed resume
- **WHEN** the page shows a job paused after a failed resume
- **THEN** the report names the exact failure and gives the cancellation command, with advice to rerun at a smaller size when there is one
- **AND** there is no Resume control

#### Scenario: Cap stop or interruption
- **WHEN** the page shows a job paused at its cap or after an interruption
- **THEN** it shows the CLI's four lines and still offers the Resume form
