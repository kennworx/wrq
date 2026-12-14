## ADDED Requirements

### Requirement: Draft peer contract
The repository SHALL provide a separate draft TypeSpec contract for capacity, offer and decision, lease renew, status and outcome, cancel, and policy summary without adding a network service.

#### Scenario: Generate the peer contract
- **WHEN** the pinned emitter compiles the peer project
- **THEN** it emits types, a client and an irpc protocol without a server
- **AND** each operation's request and reply can round-trip over a fake byte transport

### Requirement: Version and disclosure boundaries
The peer draft SHALL specify one ALPN per major version and append-only operation positions within each published version.

#### Scenario: Offer an archive
- **WHEN** an offer describes job input
- **THEN** the message carries its content identity rather than the bytes
- **AND** the contract documents the 16 MiB message limit, separate verified archive transfer and exclusion of job names and worktree paths
