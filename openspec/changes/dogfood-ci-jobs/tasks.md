## Implementation

- [x] Parse the real root `.wrq.toml` in a unit test (`crates/wrq-core/tests/wrq_ci.rs`).
- [x] Add the root `.wrq.toml` with `clippy`, `test` and `gate`.
- [x] Let `docker.compose/ci.yml` take its run, tag and checkout from the job file's variables.
- [x] Docker test: `wrq run clippy` and the script give the same exit code (`docker_dogfood_`).
- [x] Document the jobs in `just/README.md`.
- [x] Validate the OpenSpec change and run project checks.
