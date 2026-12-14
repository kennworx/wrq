## Why

#222, step 1: the front page is one table with every job and a row of plain links, so the owner
cannot see at a glance what runs now. tlcq's page has the shape to copy: a header with tabs and
status, and a Running card whose rows are two to three lines high. The Queue, Frozen and paused
cards (#223) and the Ended jobs page (#224, step 3 of 3) follow.

## What Changes

- The header has the logo tile, the name and a subtitle, tabs for Hosts and Ended jobs,
  and on the right the hosts' free memory, `live · <time>` and an icon-only Host config button (#307).
- A **Running** card, with its count, above the existing Queue table: running and stopping jobs
  only, in two-to-three-line rows (Job, Slot, Time, States, Rate /min, ETA and the row's controls
  as icon buttons that ask for confirmation as the job page does). "Nothing is running" keeps the
  card's height.
- `just shots` captures the page at 400 and 1440 px, and the Running card with nothing running and
  with three jobs running.
- An **Ended jobs** page at `/ended` (step 3): the ended jobs newest first, ten to a page, with the
  outcome and its explanation, duration, states, end time and chart and log buttons; the coordinator
  serves the path like the other pages.

## Impact

The UI, and the coordinator serving `/ended`: `App`, `Front`, `Running`, `Ended`, `JobControls` (a compact icon form for a table row),
`Button`, `just/lib/shots.js`. Existing API fields only; the rate per minute is read from the job
detail's level series. The API has no disk-free number, so the header shows memory only; it has
no engine or version, so the job cell shows the kind and size.
