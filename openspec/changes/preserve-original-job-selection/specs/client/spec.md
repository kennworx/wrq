## ADDED Requirements

### Requirement: Original job selection

Status, list and wait records SHALL expose the submitting worktree, declaration name, and selected model or tests and their options separately from the display fields when the coordinator has the saved declaration. The HTTP client list SHALL omit this field for ended jobs, including rows
pending backfill. The field SHALL be optional. The raw declaration SHALL remain private.

#### Scenario: A model is visible under a scoped reference

- **WHEN** a client in a referring worktree reads a job submitted under a different name or worktree, on a surface that exposes the original selection
- **THEN** the scoped display still identifies the reference, and the original selection identifies the submission that supplied the saved inputs

#### Scenario: The declaration is unavailable

- **WHEN** the original selection cannot be derived from the job's saved declaration
- **THEN** the record omits it rather than substituting data from a reference
