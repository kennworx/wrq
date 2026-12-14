## Why

Under load a running job can keep a stale CPU reading for minutes. A single slow job read also delays publication for unrelated jobs. See #1677.

## What changes

Bound and isolate each running job's sample. Keep the last reading when a read times out. Show a partial CPU rate when some containers still answer and name why a reading is partial or unavailable.
