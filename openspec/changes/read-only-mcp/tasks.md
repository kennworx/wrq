## 1. Read-only MCP server (issue #182)

- [x] 1.1 Test each tool's result shape against a fake coordinator API, that no tool changes the queue, and the protocol over stdio with a scripted client (initialize, tools/list, a call, a bad argument).
- [x] 1.2 Add `state` and `usable_memory_mib` to a host in `GET /api/hosts`.
- [x] 1.3 Add `wrq mcp` with `wrq_status`, `wrq_hosts`, `wrq_job` and `wrq_log`, and document them and the Claude Code setup in the crate README.
- [x] 1.4 Run the gate and strict OpenSpec validation; self-review.
- [x] 1.5 `wrq_history`: the runs of a configuration from `GET /api/history/runs` (#87), with the filters and a limit; the live estimate stays in `wrq_job` (#88).
