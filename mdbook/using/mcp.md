# MCP server

Connect an agent's Model Context Protocol client to the manager's HTTP
endpoint, for example `https://wrq.example.com/mcp`. This endpoint is
separate from `/api/v1`.

**Access is not read-only.** The server exposes both inspection and job
control tools. Only grant access to agents you trust to change jobs.

#### `mcp.tools`

The manager advertises the eight tools below. They include job controls but no submission tool.

| Task | Tools |
| --- | --- |
| Inspect the queue, a job or host capacity | `wrq_status`, `wrq_job`, `wrq_hosts` |
| Read job output or earlier model runs | `wrq_log`, `wrq_history` |
| Cancel a job, pause a model check or resume it | `wrq_cancel`, `wrq_pause`, `wrq_resume` |

Use the [CLI](cli-commands.md) to submit jobs. See
[Who can control jobs](job-control-ownership.md) for the difference between
manager controls and worktree-scoped client commands.

#### `mcp.requests`

`/mcp` accepts JSON-RPC over HTTP POST. It rejects malformed JSON, unknown methods or tools, invalid job IDs and unexpected arguments.

#### `mcp.access`

With `[auth]` enabled, both `/mcp` and `/api/v1` return 401 for unauthenticated requests. MCP accepts a valid bearer token or session cookie.
