## Why

The HTTP client and page lists depend on complete ended records in memory after schema 10 made the list facts queryable (#1635).

## What Changes

- Read ended rows for the HTTP client list and `/api/jobs` from the typed projection. Merge pending rows before paging.
- Keep the previous client's fields and ordering. `original_selection` remains available for live and paused jobs; it is optional and omitted for ended jobs on this list.
- Read Stats from the same ended-job projection without changing the wire shape. The keyed detail, exec list, startup and saves are unchanged.
