## Why

#1471 reports eight jobs waiting while both pools were nearly idle. Reserving settled jobs' peaks prevents the queue from using idle CPUs.

## What Changes

- Base overbooking on measured pool load and the newcomer's clean median CPU use.
- Keep startup reservations, the admission brake, and the existing load freeze.

## Impact

Both shared pools, waiting reasons, and the Hosts page. No config or protocol changes.
