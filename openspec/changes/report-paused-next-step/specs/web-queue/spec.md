## ADDED Requirements

### Requirement: Supplied pause guidance

The job list and detail responses SHALL carry optional `next_steps` for paused checks, in the same order and wording as the detailed CLI report. A job without a pause report SHALL omit the field.

#### Scenario: A resume fails

- **WHEN** the page reads a job whose resume failed
- **THEN** the response supplies the cause, the owner and worktree, the cancellation command, and what stays without action, without a resume command
