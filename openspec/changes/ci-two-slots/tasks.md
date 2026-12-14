## Implementation

- [x] Test: two simultaneous runs hold two slots, later runs wait first in first out, containers carry the CPU set (`just/tests/ci-slots-test.sh`, fake Docker).
- [x] Add `WRQ_CI_CPUSET` (default `16-31`) to the image build and the compose service.
- [x] Make the Docker-backed tests safe for two gates at once (#179), then default `WRQ_CI_SLOTS` to 2.
- [x] Update `just/README.md`, `GLOSSARY.md` and `docs/pve-operator.md`.
- [x] Validate the OpenSpec change and run project checks.
