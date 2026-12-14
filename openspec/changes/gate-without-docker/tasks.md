## Implementation

- [x] Move the ten tests that need a real Docker, and the ignored gate proof, into `e2e` modules.
- [x] nextest's default filter leaves the `e2e` set out; the `e2e` profile and `just e2e` (`just/scripts/e2e.sh`) run it.
- [x] Drop the `docker-job` service, its socket and the CI image's shim; `DOCKER_HOST` names an unreachable address.
- [x] The gate step `no-docker` (`just/scripts/no-docker-check.sh`, `just/lib/docker-text.txt`).
- [x] Tests: `wrq_ci.rs`, `just/tests/no-docker-check-test.sh`, `just/tests/e2e-test.sh`, `gate.fail-no-docker`.
- [x] Say it in `AGENTS.md`, `just/README.md` and `docs/pve-operator.md`.
- [x] Validate the OpenSpec change and run project checks.
