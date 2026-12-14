## Implementation

- [x] A maintenance pass holds one attempt's output at a time (`Attempt::without_output`).
- [x] The ledger keeps the newest 500 ended container jobs (`ENDED_KEPT`), never an ended model check; the History list and the Stats page cover only what it keeps.
- [x] The lines of an ended attempt are counted once; the job list shows the count.
- [x] An archive is read as a stream.
- [x] `MALLOC_ARENA_MAX=2` in the runner image.
- [x] `e2e_memory_tests`: with a test cap of 50, the peak after 200 ended jobs is within 12 MiB of that after 100 (`just e2e`, outside the gate).
- [x] Say it in `docs/pve-operator.md`; validate OpenSpec and run the project checks.
