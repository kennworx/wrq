## ADDED Requirements

### Requirement: Record queue results for each model

Each model directory under `models/`, including a TLA+ twin, SHALL keep a
`RESULTS.md` with one generated row per declared native configuration.

#### Scenario: Generate the table from completed jobs
- **WHEN** a developer runs `just models-results` for all models or one named model
- **THEN** the recipe submits the configurations and waits for their verdicts
- **AND** if all configurations for a model end as expected, the recipe writes their outcomes, checker figures and short content ids without replacing the run paragraph

#### Scenario: Reject stale or missing results
- **WHEN** a model lacks a results table or its sources or configuration declarations changed without regenerating the table
- **THEN** the gate names the model and fails without submitting a job

#### Scenario: Check only a Quint model's own inputs
- **WHEN** a Quint model is submitted or its table is checked for freshness
- **THEN** both checks use the `.qnt` files under its model directory and the Git-visible files they import transitively
- **AND** an import that cannot be packaged fails with the model and import named
- **AND** editing an unrelated model does not stale this model's table
