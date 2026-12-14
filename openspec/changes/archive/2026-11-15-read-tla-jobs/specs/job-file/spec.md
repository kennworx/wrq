## MODIFIED Requirements

### Requirement: Other kinds are listed but not run yet
A job of kind `quint` SHALL be accepted in the file, and asking for it SHALL be an error saying
its submission is not implemented. TLA declarations SHALL be checked and available for submission,
while the container-only accessor SHALL refuse TLA and Quint declarations.

#### Scenario: A TLA job asked for
- **WHEN** `model` is a valid `tla` job
- **THEN** its TLA declaration is available and the container jobs still load

#### Scenario: An unsupported Quint job
- **WHEN** `model` is a `quint` job
- **THEN** asking to submit it is refused explicitly
