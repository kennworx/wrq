## ADDED Requirements

### Requirement: A maintenance pass holds one attempt's output at a time
A maintenance pass SHALL read and poll each saved attempt alone and keep, for the sweep and the retention, only its
phase, end, cleaning and built images, never its log, steps, level series or facts. An attempt it expires SHALL keep
its facts without its log.

#### Scenario: Many ended attempts on disk
- **WHEN** the host holds many ended attempts with long logs
- **THEN** a pass takes memory for one attempt's output, not for all of them

#### Scenario: An attempt expires
- **WHEN** retention expires an ended attempt
- **THEN** its steps and facts are kept in its expired record and its log is dropped
