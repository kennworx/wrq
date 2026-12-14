# coordinator-api Specification

## Purpose
Expose the coordinator's jobs, resources, ledger and controls to LAN clients, with bounded
access to long retained logs through windows, search, downloads and live tails.

## Requirements

### Requirement: Coordinator HTTP records and controls
The coordinator SHALL listen on a configurable separate HTTP port, expose prototype-compatible
jobs and details, hosts with ledger allocations/lending/waits, history filtered by project,
worktree, kind, outcome and time, and the loaded read-only config with load time.

#### Scenario: Change queued priority
- **WHEN** a client changes a queued job's priority
- **THEN** admission order changes durably without changing FIFO order among equal priorities
- **AND** changing an active or ended job's priority is refused

Details SHALL include steps, CPU/memory series, last-output age and peak memory. Cancel and queued
priority changes SHALL commit through coordinator operations. LAN access SHALL require no server prompt.
HTTP overload replies SHALL use a bounded responder outside the coordinator loop, including when
pipelined behind a live tail. Step events SHALL be paired in timestamp order with normalized
states; starts SHALL precede completions at equal timestamps. Jump targets SHALL identify the
actual retained start marker by timestamp, depth and name.

#### Scenario: Overload is pipelined behind a tail
- **WHEN** all normal HTTP handlers are occupied and another request follows an open SSE response
- **THEN** waiting to reject that request does not block coordinator operations or shutdown
- **AND** overload responder concurrency remains bounded

#### Scenario: Step starts share a timestamp
- **WHEN** nested starts have the same name and timestamp, or ordinary output contains that name
- **THEN** each jump target identifies its exact retained start marker
- **AND** a removed start keeps a null jump target

#### Scenario: Step events arrive from different streams
- **WHEN** a completion is collected before an earlier start from another stream
- **THEN** the timeline pairs them by timestamp as one completed step
- **AND** unmatched completions still use passed or failed states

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

#### Scenario: A paused log expires
- **WHEN** the runner expires a paused attempt's log
- **THEN** its HTTP log endpoints return the explicit expired-log error
- **AND** the job remains paused with its checkpoint and outcome

### Requirement: TLA job records
Jobs and history SHALL accept container and TLA records in the same store. A TLA record SHALL
expose its kind, spec module, selected size and content cache id, with CPU and memory demand
derived from the selected size.

#### Scenario: A TLA job shares the queue
- **WHEN** the fixture store contains a container job and a TLA job
- **THEN** jobs and individual details return successfully with each job's kind and resources
- **AND** kind filters select the corresponding records, including ended TLA history

Kind filters SHALL use the actual record kind in both lists. The selected size SHALL survive
completion, including when chosen from history; queued older records SHALL recover their selected
size from the ledger. Waiting reasons SHALL report the actual admission obstacle. Log URLs SHALL
remain keyed by content id and read the current attempt.

#### Scenario: History selects the size
- **WHEN** a previous duration selects medium without a submitted override
- **THEN** the job and its ended history retain medium with its CPU and memory demand

#### Scenario: Host-specific waiting obstacles
- **WHEN** a pinned job waits for memory on its owning host
- **THEN** that host reports the memory obstacle and an incompatible host reports the pin

#### Scenario: Explicit resubmission changes the attempt
- **WHEN** noncacheable content is resubmitted under the same content id
- **THEN** windows, downloads and newly opened tails read the new attempt's log at the same job URL

### Requirement: Stream-filtered log windows
The coordinator SHALL serve bounded windows and tail batches filtered by stream, with indexes and totals in the filtered view.

#### Scenario: Inspect stderr
- **WHEN** a client requests a window filtered to stderr
- **THEN** its total and indexes count stderr records and any retention markers
- **AND** the response retains each record's durable sequence

### Requirement: Stable finalized log snapshots
Snapshot refresh SHALL update runner log expiration metadata without changing a
finalized job's state, outcome or checkpoint.

#### Scenario: A paused snapshot expires
- **WHEN** a paused attempt's runner log expires
- **THEN** the HTTP API reports expired logs while the job remains paused with its checkpoint and outcome
