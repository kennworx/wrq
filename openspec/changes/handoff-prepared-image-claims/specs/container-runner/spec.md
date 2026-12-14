## ADDED Requirements

### Requirement: Runner handoff of a prepared image claim

When a prepared start supplies a claim token, the runner SHALL verify that the exact token still protects the inspected ordinary Compose build images and the versioned declared base image, if present, before creating containers. Callers on the legacy tokenless path remain supported. This change SHALL NOT enable image removal.

#### Scenario: A settled attempt and a live attempt share an image after restart

- **WHEN** recovery cleans up a project whose Compose create is known to have settled, and another attempt still uses the same prepared image
- **THEN** recovery releases only the cleaned project's exact token and preserves the other claim

#### Scenario: Compose create settlement is unknown

- **WHEN** the runner cannot prove that a previous Compose create settled
- **THEN** it retains the claim even if the project has no observed containers
