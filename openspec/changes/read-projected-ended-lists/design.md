## Decisions

- Read ready and pending ended rows, including child rows, in one SQLite read transaction. A missing projection checksum marks a pending row.
- Keep active and not-yet-durable jobs in the published snapshot. The cursor uses the actual end time or submission time, not the attempt-end display fallback.
- `/api/jobs` uses the primary source for project and worktree filters, not references. Its bounded response keeps the existing cursor header and truncation rules; `all=1` keeps full rows in ID order.
- `/api/stats` needs Stats end times and counted outcomes, submission and attempt times, declared and admitted figures, selected model sizes, peaks, metered use, wait spans, and source and Forge attribution. Choices and Forge repository naming use all retained jobs, even outside the selected window. Keep the Stats wire response and the separate metric-store query unchanged.
