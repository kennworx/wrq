## ADDED Requirements

### Requirement: Optional scratch storage path

The host config MAY set `[storage] scratch_dir` to an absolute path; it SHALL default to absent,
and a relative path SHALL be refused. The config response SHALL retain this setting. The setting
alone SHALL NOT redirect volumes or move runner state and checkpoints.

#### Scenario: Configured path

- **WHEN** `storage.scratch_dir` is `/srv/ci/scratch`
- **THEN** the parsed host config and config response retain that path

#### Scenario: Missing or relative path

- **WHEN** `scratch_dir` is omitted or is relative
- **THEN** it is absent when omitted and the relative path is refused
