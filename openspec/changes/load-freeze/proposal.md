## Why

Load-aware admission cannot relieve a tests pool whose already-running jobs burst together (#1328).

## What Changes

- At the existing hold threshold, pause eligible jobs if tests declarations exceed capacity: overbooked tests-pool admissions and confirmed reclaimed borrowers, including Forgejo CI (#1442).
- Thaw on the first fresh ten-second reading at or below the resume threshold, without testing forecast burst headroom (#1495). Keep the hold local to the job's pool until the owning runner confirms.

## Impact

Tests-pool admission, runner freeze controls, and waiting and frozen job views. The CI freeze cap can be set on the owning host (#1498).
