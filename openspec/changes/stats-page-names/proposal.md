## Why

#306, step 2: the owner wants the numbers the manager collected by hand on a page, always current. Step 1 (#314) gave the answer, `/api/stats`; this step is the per-name table with a verdict in words.

## What Changes

- A **Stats** tab in the top bar, next to Ended jobs, opens `/stats` (the coordinator serves the path like the other pages): a table of the job names, each with its runs and outcome counts, declared against peak memory, CPUs, running time against the size's time cap, queue wait and the memory wasted.
- Every column sorts; the default order is the biggest waste first.
- A verdict column says in words what the numbers mean, by rules printed under the title.
- Filters for project, kind, outcome and window read the answer again; a job name opens its latest job's page.
- Name rows in `/api/stats` gain `latest_job`, the id of the job of that name that ended last.
- The host totals and the per-size table are step 3.

## Capabilities

### Modified Capabilities

- `web-queue`: the Stats page.
- `coordinator-api`: `latest_job` on a name row.

## Impact

`ui/src` (`Stats`, `statsVerdict`, `App`, `api`, `format`, `ui`), `just/lib/shots.js`, `wrq-coordinator` (`stats.rs`, `http.rs`, `API.md`).
