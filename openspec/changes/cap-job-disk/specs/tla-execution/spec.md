## ADDED Requirements

### Requirement: Stop at the disk cap

The supervisor SHALL sum the lengths of the files under the job's `state/scratch`, `state/recover` and
`state/emit` on its heartbeat, within a time limit, and when the sum reaches the disk cap of the job's
size it SHALL stop the engine at once, without waiting for a checkpoint. A sum cut short by the time
limit SHALL count as the lower bound it is. The stop SHALL be a `cap` pause whose reason names the cap
and the size reached when a complete checkpoint exists, and an error naming them when none does. A job
whose size has no disk cap SHALL never be stopped for disk.

#### Scenario: A checkpoint exists

- **WHEN** an engine with a complete checkpoint writes more than its cap
- **THEN** the job is paused with the kind `cap` and the reason `at its disk cap of 1.0 GiB (2.0 GiB reached); checkpoint <name>`

#### Scenario: No checkpoint exists

- **WHEN** an engine without a complete checkpoint writes more than its cap
- **THEN** the job ends with the error `at its disk cap of 1.0 GiB (3.0 GiB reached); no complete checkpoint was retained`

#### Scenario: A resume at a bigger size continues

- **WHEN** a job paused at the disk cap of small is resumed at medium, whose cap is above the data it kept
- **THEN** the engine runs on and is not stopped for disk

#### Scenario: Below the cap

- **WHEN** an engine writes less than its cap, or its size has no cap
- **THEN** it is not stopped for disk
