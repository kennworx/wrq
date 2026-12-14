# Job list reads

`GET /api/jobs` returns bounded summary pages: active jobs first, then the newest 100 ended by
default, at most 200 rows and less than 200,000 encoded bytes. Continue with `before` from
`X-Wrq-Next-Before`. `X-Wrq-Snapshot-Age-Ms` is the age of the snapshot used for the page,
in milliseconds. The versioned client list and socket `ls` report it as the optional
`snapshot_age_ms` field; `wrq ls` writes the age on stderr, leaving the JSON array unchanged.
Display strings are limited to 512 UTF-8 bytes and arrays and maps to 64
entries; `truncated` marks a shortened row. The Ended page gets its rows from `/api/history`.
MCP status explicitly requests the unbounded legacy list with `?all=1` to cover all active jobs.
See the [coordinator HTTP API](../crates/wrq-coordinator/API.md) for filters and details.
