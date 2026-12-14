## MODIFIED Requirements

### Requirement: Coordinator HTTP records and controls
The coordinator SHALL listen on a configurable separate HTTP port, expose prototype-compatible
jobs and details, hosts with ledger allocations/lending/waits, history filtered by project,
worktree, kind, outcome and time, and the loaded read-only config with load time. Details SHALL
include steps, CPU/memory series, last-output age and peak memory. Cancel and queued priority
changes SHALL commit through coordinator operations. LAN access SHALL require no server prompt.
HTTP overload replies SHALL use a bounded responder outside the coordinator loop, including when
pipelined behind a live tail. Step events SHALL be paired in timestamp order with normalized
states; starts SHALL precede completions at equal timestamps. Jump targets SHALL identify the
actual retained start marker by timestamp, depth and name.

#### Scenario: Change queued priority
- **WHEN** a client changes a queued job's priority
- **THEN** admission order changes durably without changing FIFO order among equal priorities
- **AND** changing an active or ended job's priority is refused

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
