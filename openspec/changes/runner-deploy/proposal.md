## Why

Step 4 of #292, the last: the switch of steps 2 and 3 needs a way to put a build into the volume, and a way to read which version runs. Today the owner builds an image and removes the container (`just runner-image`, `just runner-down`, `just runner-up`), which puts every running job at risk, and nothing says which build the runner runs.

## What Changes

- `just runner-deploy` builds this checkout with the runner image's Dockerfile on the Docker host (the CI image's toolchain, the web build with its tests), places the binary, the page and a `manifest.toml` that the binary itself reports as `versions/<crate version>-<unix time>/` in the state volume, calls `wrq reload`, and waits until the runner answers as that version and has reconciled its jobs. A version the runner refuses, or does not switch to, is taken out of the volume again. A runner that does not answer as the version in time is reported (the runner gives the version up and rolls back itself). The temporary image is removed. `just runner-image` stays for the first install.
- `wrq version --runner` asks the runner which version it runs (the verb `version`, answered with `runner_version`). `GET /api/status` carries the same `version`, and the page shows it under the name in its header.
- The page of a switched-to version is served from `versions/<version>/ui` beside its binary, so a rollback serves its own page.
- `docs/pve-operator.md` says how to deploy while jobs run, how to read the running version and how to roll back by hand.

## Capabilities

### Modified Capabilities

- `runner-deployment`: deploy, the page beside the binary.
- `client`: `version --runner`.
- `web-queue`: the page shows the version.
- `coordinator-api`: `version` in `/api/status`.

## Impact

`wrq-coordinator` (verb `version`, `/api/status`, the page's directory), `wrq-cli` (`version --runner`), `ui`, `just/scripts/runner.sh`, `justfile`, `GLOSSARY.md`, `docs/pve-operator.md`, `crates/wrq-coordinator/API.md`. No protocol bump (`runner_version` is an optional field of the response).
