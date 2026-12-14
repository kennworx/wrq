## ADDED Requirements

### Requirement: Declare rerun on loss

Container, TLA and Quint job declarations SHALL accept an optional boolean `rerun_on_loss`, defaulting to false. A new job SHALL preserve the selected value in its saved declaration. Reusing a live or cached model job SHALL NOT replace the value already saved with that job. A receiver that predates the option SHALL be able to consume the submission or runner request without recognizing the option. The declaration itself SHALL NOT change placement eligibility or loss handling.

#### Scenario: Submit a file containing the new option
- **WHEN** a client submits a job from a file that declares `rerun_on_loss`
- **THEN** a supporting coordinator saves the selected job's opt-in and an older coordinator or runner can read the compatible TOML without interpreting the opt-in
