## Why

#86 step 2c: the level series is proven by unit tests with fake facts, but nothing runs a
fake engine through the real runner and coordinator under Docker and reads the series back
from the coordinator's Store.

## What Changes

- A Docker-backed check, `docker_fake_engine_run_stores_a_level_series`, runs under `just ci gate`.
- No production code changes.

## Impact

Coordinator tests only.
