## ADDED Requirements

### Requirement: Preserve the evidence and inputs for a refused start

A claimed start SHALL NOT return a proven refusal if its durable acceptance entry exists but its attempt facts are missing. The pool SHALL retain the placement inputs and first marker of a selected admission across serialization so they can be restored together with the release of its resource reservation after a proven refusal. This slice SHALL NOT enable automatic retry or image removal.

#### Scenario: Accepted start loses its attempt facts

- **WHEN** the runner receives a claimed start for an attempt with a durable acceptance entry but no recoverable facts
- **THEN** the runner reports uncertainty without authorizing requeue or release of the reservation

#### Scenario: Restore placement after reloading the ledger

- **WHEN** the pool loads a selected admission and applies a proven refusal
- **THEN** it restores the original placement inputs and first marker and releases the admission reservation
