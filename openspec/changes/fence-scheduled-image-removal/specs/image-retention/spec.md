## ADDED Requirements

### Requirement: Scheduled image reservation boundary

Before creating a scheduled removal reservation for a runner-scoped prepared image, the runner SHALL check the coordinator's live queued build keys. Key registration and the durable image ID reservation SHALL be mutually exclusive. Unknown keys SHALL defer shared tagged image removal. A tagged job image SHALL require the runner's own content-keyed prepared tag, not only inherited labels.

Alias lookup and publication SHALL NOT use an image ID with a pending sweep reservation. The scheduled sweep SHALL release its key and alias guards after the reservation and before further engine reads or deletion. The one-time cleanup and teardown eligibility rules are unchanged.

#### Scenario: A probe starts after the sweep's inventory read

- **WHEN** the coordinator registers an unresolved probe before the sweep reserves a prepared image
- **THEN** the sweep defers the removal while the keys are unknown
- **AND** it keeps an image that a subsequently resolved queued build key references

#### Scenario: The removal reservation write stalls

- **WHEN** the scheduled sweep holds the key guard to persist a removal reservation
- **THEN** the coordinator continues serving requests
- **AND** it retains the previous key protection and defers probe publication and launch or retry until a later tick

#### Scenario: An engine delete is slow

- **WHEN** the scheduled sweep has reserved one image and is waiting for its removal
- **THEN** unrelated alias lookup can proceed
- **AND** wrq refuses to publish an alias from the reserved ID
