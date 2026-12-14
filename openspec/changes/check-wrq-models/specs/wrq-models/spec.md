## ADDED Requirements

### Requirement: Check wrq's own models

The repository SHALL keep protocol models under `models/` and offer a short check and a separate native model check through its own queue.

#### Scenario: Run the short check
- **WHEN** a developer runs `just models`
- **THEN** wrq queues a time-capped container job which typechecks and runs a bounded Quint simulation of each model

#### Scenario: Reject a broken model in the gate
- **WHEN** a model fails typechecking or bounded simulation, or the simulation produces no initialized trace
- **THEN** the gate's `models` step fails without submitting additional jobs

#### Scenario: Run deep checks separately
- **WHEN** a developer runs `just models-deep`
- **THEN** wrq submits the declared, time-capped native model jobs and the recipe waits for every configuration job reported by a submission before returning any failure
- **AND** the gate does not run these checks
