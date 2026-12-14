## ADDED Requirements

### Requirement: Select CI resources from labels

The host's Forgejo configuration SHALL list allowed CPU counts and memory counts in GiB and a default for each, initially 4 CPUs and 8 GiB. The coordinator SHALL select each dimension from a `cpu-N` or `mem-N` runs-on label, or its default if omitted. Malformed, duplicate or unsupported sizing labels SHALL leave the job waiting and report a reason. The selected resources SHALL be passed to the CI job request. The combined allowed labels SHALL be available as data without registering a runner.

#### Scenario: Both dimensions supplied

- **WHEN** a job requests `cpu-2` and `mem-4` and both values are allowed
- **THEN** its CI request has 2 CPUs and 4 GiB memory

#### Scenario: One dimension omitted

- **WHEN** a job requests only `cpu-2`
- **THEN** its CI request uses 2 CPUs and the configured default memory

#### Scenario: Unsupported value

- **WHEN** a job requests an unsupported CPU count
- **THEN** it remains waiting and the reason identifies the label
