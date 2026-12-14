## Why

Restarting the runner container cuts active Forgejo one-job exec streams even when their
containers survive (#1486). The live deploy guard and placement-directory cleanup already
shipped for #1339; the planned unit restart needs a guard of its own.

## What Changes

Add a local Quadlet restart command that holds admission, refuses active Forgejo one-jobs,
and verifies readiness without releasing admission. Direct stops and crashes are unchanged.
