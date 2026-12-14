## Implementation

- [x] The retention pass keeps an input only for a job that has not ended.
- [x] The coordinator removes the input right when a job ends, after saving the ending state.
- [x] Tests in `input_retention_tests.rs`, and the host-lost scenario in `pool_contact_tests.rs`.
- [x] Say it in `docs/pve-operator.md` and `DESIGN.md`.
- [x] Validate the OpenSpec change and run project checks.
