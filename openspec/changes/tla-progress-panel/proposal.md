## Why

#68 step 2 of 3: the level series (#86), its estimate (#159) and the probe exist, and `wrq status`
shows them (#197), but the web page does not. A person watching a TLA or Quint job's page sees
steps, CPU and memory, not how far the check has got.

## What Changes

- The job detail record of a TLA or Quint job carries a `tla` block: its level rows, the latest
  counters and estimate, the sentence for a withheld estimate, the time cap, whether the latest
  level is coarse, and the probe.
- The job page shows a progress panel for those jobs: counters, the growth curve of distinct states
  and queue, the estimate, the size and its cap, and the probe's verdict at a pause. It marks a
  coarse (TLC) resolution, says so when no level has been reported, and thins a long series for
  drawing. A marked slot in the panel is left for the comparison with earlier runs (#88).
- The preview fixture's TLA job runs with a level series, and `just shots` captures its page.

## Impact

`wrq-coordinator` (an additive `tla` field on the job detail record; the plain list is unchanged),
the UI (`TlaPanel`), `just/lib/shots.js`. The `web-queue` and `coordinator-api` specs and the glossary
gain the panel.
