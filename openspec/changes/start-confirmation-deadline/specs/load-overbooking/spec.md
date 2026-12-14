## ADDED Requirements

### Requirement: Bound shared CPU start confirmation
The start confirmation deadline SHALL default to 120 seconds. Zero disables the deadline. A confirmed grant SHALL retain the existing ramp expiry. A runner that does not advertise the fence SHALL keep the ordinary start and host-loss behavior.

#### Scenario: Proof-gated expiry
- **GIVEN** `start_confirm_secs` is 120 and a shared CPU grant is still unconfirmed
- **WHEN** the coordinator reaches the deadline and the owning runner proves that the exact attempt never started or finished and was cleaned up
- **THEN** the ledger frees the grant and requeues the job with a new attempt number and `start not confirmed after 120 s`

#### Scenario: A live attempt is verified
- **GIVEN** a shared CPU grant missed its start confirmation deadline
- **WHEN** the owning runner verifies that the attempt is still running
- **THEN** the coordinator confirms that attempt, notes the reconciliation and does not grant a successor

#### Scenario: No proof has arrived
- **GIVEN** a shared CPU grant missed its start confirmation deadline on a capable runner
- **WHEN** the runner is unreachable or has not supplied proof
- **THEN** the coordinator retains the reservation under the existing host-loss grace and CPU hold rules and reports `start not confirmed, waiting for runner proof (<age>)`.

### Requirement: Fence a closed start on the runner
A capable runner SHALL advertise a close-and-report verb for a specific attempt. It SHALL durably refuse to launch that attempt after closing it, without stopping an already-running attempt. It SHALL NOT report non-start or cleanup while launch or cleanup remains uncertain. The launch budget, if supplied, is relative to receipt on the runner's monotonic clock; a restart invalidates that receipt, and placement supplies the budget at prepare. The Unix deadline is ledger and reporting information only: the durable fence and owning runner's proof, not clock agreement, govern release.

#### Scenario: The start reply is lost after launch
- **GIVEN** a runner started the attempt and the coordinator did not receive the reply
- **WHEN** the coordinator asks the runner to close that attempt
- **THEN** the runner reports the live attempt and refuses a repeated start, including after restart.

#### Scenario: The grant expires during preparation
- **GIVEN** a runner received a start with a remaining launch budget
- **WHEN** preparation uses up the budget or the runner loses the receipt on restart
- **THEN** the runner does not launch the job's containers.
