## ADDED Requirements

### Requirement: A one-job announces labels whatever its registration format

The coordinator SHALL make the one-job announce labels for every registration: the labels the registration carries itself when it has some, else the host's `job_label` and its CPU and memory profiles on the host's `job_image`. For a connections registration they are the connection's `labels`; for a `.runner` registration, which the runner reads no labels from, they are `runner.labels` of the generated config, which then holds no connection and no token.

#### Scenario: A `.runner` card without labels

- **WHEN** the registration is a `.runner` JSON without `labels`
- **THEN** `runner.labels` of the generated config names the `job_label` and each `cpu-N` and `mem-N`, and the container is given the config and the card as `/data/.runner`

#### Scenario: A registration with labels of its own

- **WHEN** the registration carries labels
- **THEN** the generated config announces those and not wrq's
