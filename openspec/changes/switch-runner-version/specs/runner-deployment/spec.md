## ADDED Requirements

### Requirement: Switch to a newer version in place

A runner SHALL, on `wrq reload` or SIGHUP, after it has read its host config, look in the `versions` directory of its state directory for `<version>/wrq`, an executable file whose version is above the running one, versions comparing by the numbers in their names. When there is one it SHALL stop placing work, drain its in-flight calls and save its ledger as on SIGTERM, then `exec` the newest such binary in the same process with the same arguments, so its container does not stop and the jobs' containers keep running. The new version SHALL start as after a runner stop, reconciling the running jobs with Docker and answering `recovering` meanwhile, and SHALL take over the listening socket, so a request made during the switch is answered by the new version. A stop by SIGTERM SHALL win over a switch.

#### Scenario: A running job survives a switch

- **WHEN** a container job and a TLA job run and `wrq reload` finds a newer version in the volume
- **THEN** the runner keeps its pid, runs the new binary, both jobs' containers are the same, and the new version goes on observing them

#### Scenario: A request during a switch is not lost

- **WHEN** a job is submitted while the runner switches
- **THEN** the submission is accepted by the new version and the job is queued

#### Scenario: Nothing newer

- **WHEN** the volume holds no version above the running one, or its binary is not executable
- **THEN** `wrq reload` only reads the host config and the runner keeps running

#### Scenario: A hangup switches too

- **WHEN** the runner receives SIGHUP and the volume holds a newer version
- **THEN** it reloads the host config and switches as `wrq reload` does
