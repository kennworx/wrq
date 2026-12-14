## ADDED Requirements

### Requirement: Durable prepared Compose image claims

The runner SHALL store claims that associate its instance, attempt, and build keys with their inspected image IDs. Claim transitions SHALL require the exact token and expected phase. A Starting claim SHALL persist until explicitly released with settlement evidence; neither age nor missing containers is evidence. The store SHALL serialize image inspection and claim publication or handoff against guarded removal. This slice SHALL leave the removal gate disabled in production.

#### Scenario: Late release for an earlier readiness reply

- **WHEN** a new Ready token supersedes an earlier one for the same attempt
- **THEN** a release using the earlier token SHALL NOT release the current claim

#### Scenario: Removal during a start

- **WHEN** an exact token is handed off to a start whose image IDs still match
- **THEN** the Starting record SHALL protect those IDs even after the handoff lock is released
