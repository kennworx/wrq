## Implementation

- [x] Test first: a fake `wrq` and a stub script for the three modes, the probe bound, the client lookup, the exit code, the log and terminal, and an interrupt (`just/tests/ci-via-test.sh`).
- [x] Add `just/scripts/ci-via.sh` and route `just ci gate`, `test` and `clippy` through it.
- [x] Document `WRQ_CI_VIA`, `WRQ_CI_PROBE_SECS`, `WRQ_BIN` and how to get the client in `just/README.md`; update `GLOSSARY.md`.
- [x] Validate the OpenSpec change and run project checks.
