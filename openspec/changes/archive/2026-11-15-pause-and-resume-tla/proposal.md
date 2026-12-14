## Why
#56 requires explicit checkpoint recovery instead of killing a TLA job at its cap.

## What changes
Pause at the next complete checkpoint after the running time cap; report the final queue probe,
release admission, and add `wrq tla resume` with size, timeout and memory overrides. Preserve
checkpoint copies independently of attempt retention and give every resume a fresh attempt id.

## Impact
TLA supervisor, runner settlement, ledger admission, durable coordinator records and CLI.
