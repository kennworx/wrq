## Replay wait

- [x] Keep empty waits out of the ordinary HTTP handler pool.
- [x] Wake on publication or deadline without polling; retain legacy response bytes.
- [x] Separate deliberate empty waits from slow replay processing.
