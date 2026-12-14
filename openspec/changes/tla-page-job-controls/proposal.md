## Why

#68 step 3 of 3: the verbs `pause`, `resume`, `freeze`, `unfreeze`, `hold` and `release` and their
HTTP endpoints exist (#199), and the job page shows a TLA job's progress (#200), but the page
cannot act on a job. Anyone on the LAN may use the controls, so the confirmation of a destructive
one belongs in the page (#23).

## What Changes

- The job page offers cancel and a priority form for every active job; only a queued or held job
  takes a new priority, so the form is off for the rest.
- For a TLA or Quint job it also offers pause at the next checkpoint and freeze (running),
  unfreeze (frozen), hold with an optional reason (queued) and release (held), and, for a paused
  job, cancel (which discards its checkpoint) and a resume form for a new size, timeout (minutes) and memory (GiB).
- Cancel, pause and freeze ask for confirmation in the page before anything is sent. A refusal
  from the server is shown in its words, and the page re-reads the job after every call.
- The job record's TypeScript type gains the `frozen` and `held` states, `hold` and
  `pause_requested`; a frozen job's log keeps following.

## Impact

The UI only: `JobControls`, `api.control` and `api.priority`, the job page. The `web-queue` spec
gains the controls. No coordinator change.
