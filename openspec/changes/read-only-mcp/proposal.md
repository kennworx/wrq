## Why

Manager and planning agents look at the queue and the hosts by scraping `docker exec` output and
`tmp/ci-*.log`. The owner decided on 2026-11-16 that wrq gets a read-only MCP server for them
([#182](https://git.pve.local/sergey/wrq/issues/182)). Agents that run jobs keep the CLI, which
streams, keeps the exit-code contract and prints the once-a-minute `wrq:` line.

## What Changes

- `wrq mcp` serves MCP over stdio with five read-only tools: `wrq_status` (the queue and running
  jobs, what a queued job waits for, the hold of the queue), `wrq_hosts` (state, free and lent CPUs,
  memory against the ledger), `wrq_job` (one job in full, with a model check's progress),
  `wrq_log` (a window of at most 200 records of a job's log) and `wrq_history` (below).
- It is a client of the coordinator's HTTP API (`GET` only) at `WRQ_URL`: no new service, port,
  token or credential. The hosts and log routes exist only there, not as `wrq vm` verbs.
- `GET /api/hosts` adds each host's `state` (up, silent or down) and `usable_memory_mib`, so a
  client can show memory used against the ledger. Additive: no protocol bump.
- `wrq_history` lists the earlier runs of a TLA or Quint configuration from `GET /api/history/runs`,
  with durations, peaks and whether each is comparable; the live estimate of #88 stays in `wrq_job`.
- Not in this change: every tool that changes the queue. Writes
  stay in the CLI; a later write tool needs the owner's word.

## Capabilities

### Modified Capabilities

- `client`: the `mcp` command and its tools.
- `coordinator-api`: `state` and `usable_memory_mib` of a host.

## Impact

`wrq-cli` gains `ureq` (already in the build through `wrq-coordinator`). The README of the crate
documents the tools and how to add the server to a Claude Code session.
