## MODIFIED Requirements

### Requirement: Acknowledge runner retention protection
Runners SHALL keep accepted checkpoint identities until the coordinator explicitly
retires them after final observation, except an accepted attempt reconciled under
"Reconcile accepted attempts the coordinator does not list". A snapshot SHALL NOT
retire starts it predates.
Explicit retirement SHALL permit expired checkpoint/input pruning.
Archive publication and pruning SHALL exclude each other while other attempts'
observation and cancellation remain available during a build.

#### Scenario: Retire an observed paused checkpoint
- **WHEN** a coordinator explicitly retires a paused checkpoint after resume succeeds or cancellation
- **THEN** historical checkpoint metadata does not prevent expired file pruning

#### Scenario: Stop another attempt during a build
- **WHEN** one start is building its image
- **THEN** another attempt can be observed and cancelled without waiting for the build

## ADDED Requirements

### Requirement: Reconcile accepted attempts the coordinator does not list
A runner SHALL give each start it accepts the next number of a counter that never decreases and survives restarts, and SHALL keep it with its accepted record. A repeated start of an accepted attempt keeps its first number, and a record written before this requirement gets a number above every one given so far when first read. Each `runner-retain` reply SHALL carry the runner's instance id and the highest number given so far. The coordinator SHALL send with each host's snapshot the instance id and number of the last `runner-retain` reply it received from that host, as the snapshot's coverage, and SHALL send none before its first reply from the host or after its own restart. A snapshot lists an attempt when it names it as live, as a kept checkpoint reference or as retired.

A runner SHALL stop protecting an accepted attempt only when all of these hold: it has no local state (its attempt directory holds no `state.json`), the coverage names this runner's instance id, its number is within the covered number, and the snapshot does not list it. The orphan sweep SHALL then treat its labelled resources like those of any unknown job: it removes them only after the orphan grace period, and only when their own labels carry this runner's instance id and host. Every other accepted attempt keeps today's protection. This narrows the protection of accepted attempts in "Acknowledge runner retention protection" and in the "Runner orphan reconciliation" requirement of the pending `runner-orphan-sweep` change.

#### Scenario: A start is newer than the snapshot
- **WHEN** a runner accepts a start whose number is above the snapshot's covered number, the snapshot does not list it, and its resources are older than the orphan grace
- **THEN** the sweep keeps its containers, networks and volumes

#### Scenario: An unknown older attempt has no local state
- **WHEN** an accepted attempt has no local state, its number is within the covered number, and the snapshot does not list it
- **THEN** resources younger than the orphan grace period stay
- **AND** resources older than it are removed by the next sweep

#### Scenario: A known attempt is listed
- **WHEN** the snapshot lists an accepted attempt as live or as a kept checkpoint reference, whatever its number
- **THEN** the attempt keeps today's protection and the sweep never removes its resources
- **AND** a kept checkpoint reference protects resources only by keeping the attempt in the accepted record: the sweep reads the checkpoint references to leave such an attempt there, and protects through the live and accepted records

#### Scenario: An unlisted covered attempt has local state
- **WHEN** an accepted attempt has a `state.json` in its attempt directory, its number is within the covered number, and the snapshot does not list it
- **THEN** it keeps today's protection

#### Scenario: The coverage cannot be trusted
- **WHEN** the snapshot has no coverage, or the coverage names another instance id because the runner's root was lost and its counter restarted
- **THEN** the runner protects every accepted attempt as before

#### Scenario: The owner's runner container is not touched
- **WHEN** the host holds the owner's `wrq-runner` container, labelled `wrq.acceptance=33`
- **THEN** reconciliation and the sweep never stop, remove or otherwise act on it
