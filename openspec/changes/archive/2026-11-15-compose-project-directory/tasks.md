## Implementation
- [x] Add and observe failing regression tests
- [x] Use Compose's default project directory and list accepted persistent volume keys
- [x] Refuse unvalidated includes explicitly and refresh the Compose fixtures
- [x] Verify nested-file config, volume creation, outputs and mount validation
- [x] Self-review, run project checks and archive the completed change

Validation: five targeted tests passed after the regressions failed first. Workspace Clippy
reported zero warnings. The full container gate passed all 272 tests, CRAP, the per-function
90% coverage floor and documentation with warnings denied. Formatting and large-files checks
passed. One whole-change self-review round found no major issue.

This Docker Host uses the default context and `/var/run/docker.sock`. A scratch client cleanup
compatibility script translates the CI recipe's Podman-only negative label filter; that
pre-existing CI compatibility fault is reported to the Coordinator separately. No CI tooling
change is part of #71. Running the external project's full gate under wrq remains acceptance check 4 of #33.
