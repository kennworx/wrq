## ADDED Requirements

### Requirement: Archive link boundary
Archive validation SHALL resolve symlink chains against the complete job tree, including forward
references, before publishing or reusing a tree. It SHALL refuse escape and cycles, preserve safe
internal/dangling links, and prevent extraction through symlink parents.

#### Scenario: A link redirects a parent component
- **WHEN** a points to . and b points to a/../outside
- **THEN** submission is refused regardless of entry order or leading ./ paths

### Requirement: Retained results outlive logs
Age and disk-floor log eviction SHALL preserve the durable outcome returned by wait. Wait SHALL
report that logs expired. Unexpected file loss SHALL remain a host fault.

#### Scenario: Wait after deliberate eviction
- **WHEN** a job with exit code 23 has its attempt evicted under normal retention
- **THEN** a fresh wait exits 23 with a log-expiration notice, including after a restart

#### Scenario: Eviction precedes outcome observation
- **WHEN** startup recovers and evicts a completed attempt before its outcome reaches SQLite
- **THEN** its synced expiration record restores the final outcome to the coordinator

### Requirement: Reconnect omission notices
A resumed wait SHALL report newly omitted intervals after its cursor. Its next cursor SHALL
acknowledge those gaps so unchanged output does not repeat warnings.

#### Scenario: Unseen output was evicted
- **WHEN** the client printed sequence 1 and retention leaves only sequences 1 and 3
- **THEN** reconnecting after 1 reports the gap and returns sequence 3
- **AND** reconnecting after the returned cursor reports no repeated warning
