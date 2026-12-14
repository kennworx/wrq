## ADDED Requirements

### Requirement: Durable unknown image-use coverage

The combined runner SHALL maintain storage for unresolved image-use scopes and the latest time through which use is unknown. This storage SHALL NOT change sweep eligibility and SHALL NOT be opened by a split runner.

#### Scenario: Combined runner starts or returns from fallback

- **WHEN** the combined runner opens its journal
- **THEN** the unknown cutoff advances at least to that startup without erasing unresolved scopes

#### Scenario: A scope settles without an exact receipt

- **WHEN** the journal records that an unresolved scope can no longer consume images but has no exact receipt
- **THEN** it replaces the pending scope with an unknown cutoff at least as late as settlement in one durable transaction

#### Scenario: The journal reaches its bound

- **WHEN** no more pending scopes fit
- **THEN** the journal refuses the new scope without discarding any unresolved scope
