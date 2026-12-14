## 2a: Report facts

- [x] Add failing fake-fact and protocol tests.
- [x] Add sequenced level facts and coordinator persistence.
- [x] Run clippy, gate and format; commit and push.

## 2b deliverable 1: Remove runner database

- [x] Replace SQLite with a durable fact spool and update tests.
- [x] Remove snapshot and checkpoint database copying; keep progress parsing.
- [x] Run clippy, focused series tests, gate and format; commit and push.

## 2b later deliverables

- [ ] Bound the per-run report series and avoid rescanning and replaying all stored facts on every observation.
- [ ] Run clippy, gate and format; commit and push.

## 2c: Docker check

- [ ] Check a fake engine's facts in coordinator storage.
- [ ] Run strict OpenSpec validation, clippy, gate and format; commit and push.
- [ ] Self-review, open the Merge Request and request review.
