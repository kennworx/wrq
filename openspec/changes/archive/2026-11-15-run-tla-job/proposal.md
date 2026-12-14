## Why

#55 connects the TLA inputs from #54 to real checking engines through the existing container lifecycle.

## What Changes

- Build an image with pinned tlx, checked TLC jars, Java, gcc and wrq.
- Expand admitted TLA jobs into limited, CPU-pinned container jobs.
- Run `wrq exec` as supervisor, recording engine exit, counters, checkpoint and memory facts.
- Settle expected checks as passed and mismatches as unexpected, preserving Docker OOM evidence.

## Impact

Runner, coordinator admission, CLI internal exec command, image build and Docker fixtures. Pause/resume and timeout outcomes remain #56.
