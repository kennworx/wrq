## ADDED Requirements

### Requirement: Deploy a build into the running runner

`just runner-deploy` SHALL build the checkout's committed `HEAD` for the runner on the Docker host, place the binary, the page and a `manifest.toml` made from what the binary reports as `versions/<crate version>-<unix time>-g<full sha>/` of the state volume (staged apart and moved in whole), call `wrq reload`, and succeed only when the runner answers as that version and has reconciled its jobs. A version the runner refuses (exit 64) or does not switch to SHALL be removed from the volume again; one whose reload was lost SHALL be left, since it may be running. No container SHALL be stopped or removed. The temporary image SHALL be removed.

#### Scenario: A deploy while jobs run

- **WHEN** `just runner-deploy` is run
- **THEN** the volume holds the new version with its manifest and page, the runner switches to it with its jobs running, and the command says it is running the version

#### Scenario: A refused version

- **WHEN** the runner refuses the version
- **THEN** the command fails with the runner's reason, the version is removed from the volume, and the runner runs as before

#### Scenario: A version that does not become ready

- **WHEN** the runner does not answer as the version within `WRQ_DEPLOY_WAIT` (default 150) seconds
- **THEN** the command fails saying the runner may have given the version up and rolled back, and leaves the version for the runner's own `failed` record

### Requirement: The page of a version is served from beside its binary

A runner SHALL serve its page from `versions/<running version>/ui` when that directory exists, before the volume's `ui` and the image's copy, so a rolled-back version serves the page it was built with.

#### Scenario: A deployed page

- **WHEN** the running version has a `ui` directory beside its binary
- **THEN** the page is served from it
