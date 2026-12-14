## Implementation

- [x] Use the shared `cargo-registry` and `sccache` volumes in `ci.yml`, `ci-run.sh` and `.wrq.toml`.
- [x] Make the target directory the container's layer; drop the target volume, `CI_CHECKOUT` and the entry lock.
- [x] Script-level test: a run leaves only the two shared volumes (`just/tests/ci-volume-test.sh`).
- [x] Unit test of the compose file's volumes (`crates/wrq-core/tests/wrq_ci.rs`).
- [x] Document the shared caches and the cold-target cost in `just/README.md`.
- [x] Validate the OpenSpec change and run project checks.
