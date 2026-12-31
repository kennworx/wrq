## Implementation

- [x] The pin `just/deps/openspec.version`, Node and the CLI in the CI image (revision `1.99.1-3`, built on the CI Docker context).
- [x] The gate step `openspec` (`just/scripts/openspec-check.sh`), failing without the CLI.
- [x] The output case `gate.fail-openspec` and `just/tests/openspec-test.sh` with a broken fixture spec.
- [x] Document it in `just/README.md`, `AGENTS.md` and the dev brief.
- [x] Validate the OpenSpec change and run project checks.
