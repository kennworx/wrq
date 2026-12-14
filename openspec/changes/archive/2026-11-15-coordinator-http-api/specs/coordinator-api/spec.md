## ADDED Requirements

### Requirement: Coordinator HTTP records and controls
The coordinator SHALL listen on a configurable separate HTTP port, expose prototype-compatible
jobs and details, hosts with ledger allocations/lending/waits, history filtered by project,
worktree, kind, outcome and time, and the loaded read-only config with load time. Details SHALL
include steps, CPU/memory series, last-output age and peak memory. Cancel and queued priority
changes SHALL commit through coordinator operations. LAN access SHALL require no server prompt.

#### Scenario: Change queued priority
- **WHEN** a client changes a queued job's priority
- **THEN** admission order changes durably without changing FIFO order among equal priorities
- **AND** changing an active or ended job's priority is refused

### Requirement: Bounded log access
The HTTP API SHALL expose zero-based windows capped at 2000 records, case-insensitive server
search with bounded returned indexes and an exact total, merged and per-stream raw downloads,
and a server-sent-events tail. It SHALL retain stream identity and runner time order. Its memory
use SHALL depend on a window and one record rather than log length. Missing jobs, expired logs,
malformed requests and storage faults SHALL have explicit HTTP errors.

#### Scenario: Half a million retained records
- **WHEN** a client fetches a window near the end of a 500,000-line log or searches it
- **THEN** only the requested window or bounded matching indexes are retained in memory
- **AND** the response reports the full retained record count

#### Scenario: Follow a running log
- **WHEN** output is appended while a client tails it
- **THEN** bounded SSE batches deliver new records with stream identity
- **AND** a retention change is marked and the tail can resume using durable sequences
