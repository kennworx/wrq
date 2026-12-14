## ADDED Requirements

### Requirement: Read-only MCP server

`wrq mcp` SHALL serve the Model Context Protocol over stdio, as a client of the coordinator's HTTP
address in `WRQ_URL` that only reads. It SHALL refuse to start, with exit 64, when `WRQ_URL` is
missing or is not an http or https address. It SHALL offer `wrq_status`, `wrq_hosts`, `wrq_job`,
`wrq_log` and `wrq_history`, each marked read-only, and no tool that submits, runs, waits for, cancels
or re-prioritises a job, resumes, pauses, freezes or holds one, or holds the queue.

`wrq_status` SHALL list the live jobs with state, priority, size, host, pinned CPUs, elapsed or
queued time, the seconds since the last output of a running job and what a queued job waits for,
with the hold of the queue; it MAY list the most recently ended jobs. `wrq_hosts` SHALL list each
host's state, free and lent CPUs, memory used against what the ledger allows, running and waiting
jobs. `wrq_job` SHALL give one job's resources, steps, outcome and exit code, and for a model check
its progress and its latest level rows. `wrq_log` SHALL return at most 200 records of a job's log
from an index, optionally of one stream or service, with the index to continue from. `wrq_history`
SHALL list at most 50 earlier runs, newest first, of the TLA or Quint configuration named by project,
job and configuration, optionally filtered by outcome, completeness, engine or comparability, each
with its outcome, running and paused time, counters, peak memory and disk and whether it is
comparable with the reference it names, and without the level series. An argument
that is missing, of the wrong type, out of range or unknown, and a fault of the coordinator, SHALL
be a tool result marked as an error that says why, not a protocol fault.

#### Scenario: A bad argument
- **WHEN** a client calls `wrq_log` with a count of 5000
- **THEN** the result is marked as an error and says the count must be from 1 to 200
- **AND** the coordinator was asked nothing

#### Scenario: A configuration's earlier runs
- **WHEN** a client calls `wrq_history` with a project, job and configuration that have three runs, and a limit of 2
- **THEN** the result names the key and the reference, counts a total of 3 and lists the two newest runs
- **AND** each listed run says whether it is comparable with the reference
- **AND** the coordinator was asked for the run list only, not for any series

#### Scenario: No tool changes the queue
- **WHEN** a client lists the tools, or calls `wrq_cancel`
- **THEN** only the five read tools are listed, each read-only
- **AND** the call is refused as an unknown tool
