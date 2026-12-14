## ADDED Requirements

### Requirement: Exact no-build Compose create receipts

The combined runner SHALL mark image use unknown before Compose create or launch can consume an image. It SHALL disable builds for a receipt-eligible create and SHALL produce an exact receipt only from a single successful create call with a complete owned roster. Create evidence alone SHALL NOT count as launch use. The combined runner SHALL record exact use at launch only after a successful start reply, matching the durable owned roster before and after the call and verifying each container's engine start time within the call. No receipt authorizes deletion.

#### Scenario: Create refreshes a tag

- **WHEN** ordinary no-build Compose creates a complete owned roster after a pull
- **THEN** the journal records the backing IDs and create use time, not an earlier tag resolution

#### Scenario: Create use cannot be accounted for

- **WHEN** Compose does not confirm creation, create needed a retry, the roster is incomplete, or creation can use images outside the roster
- **THEN** that create scope remains unresolved, including across runner restart

#### Scenario: An explicitly authorized launch uses a roster saved before the Runner reopened

- **WHEN** an eligible launch is explicitly authorized after the `Runner` reopens with the journal, and the same complete owned roster recorded at create starts
- **THEN** the journal records the engine start time for the actual backing image of each container, even if tags changed since create
- **AND** reloading the roster does not authorize a launch or change combined-service recovery on restart

#### Scenario: Launch use cannot be accounted for

- **WHEN** the durable roster is missing, the roster or start time cannot be verified, Compose does not confirm start, or the journal commit fails
- **THEN** the launch scope remains unresolved and the journal does not advance the exact use times from that launch

#### Scenario: The Compose journal cannot allocate another scope

- **WHEN** the journal refuses a new individual scope at its bound
- **THEN** the combined runner may proceed with the Compose operation only after persisting or finding a shared unresolved overflow marker
- **AND** a receipt from any individual operation does not clear that marker
