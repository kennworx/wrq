## ADDED Requirements

### Requirement: Record the runner executable's source commit

Runner images and operator deploys SHALL build the committed source tree and record its full Git SHA as a `-g<sha>` suffix in the reported runner version and the shared manifest's `version` value. The SHA SHALL NOT participate in numeric version ordering.

#### Scenario: Run the image executable

- **WHEN** the runner runs the image's own executable
- **THEN** it reports the full commit embedded in that executable, also recorded in the image manifest

#### Scenario: Run a deployed executable

- **WHEN** the runner switches to an operator-deployed executable from the state volume
- **THEN** it reports the version recorded in that executable's volume manifest, including the deploy time and the executable's full commit, independent of the image's OCI revision

#### Scenario: Retry an interrupted runner image tag

- **WHEN** the requested image tag already exists
- **THEN** recovery retags it only if both its OCI revision and its executable provenance label name the requested commit, along with the existing tag checks

#### Scenario: Retain rollback builds while a candidate is staged

- **WHEN** a staged runner version is newer than the running and rollback versions
- **THEN** daily retention leaves the staged build alone and does not count it when selecting retained builds and image records

#### Scenario: Run a legacy volume version

- **WHEN** the running volume version has no recorded commit
- **THEN** the update check reports that the current runner commit is unknown, without guessing from the image revision or rewriting the volume version
