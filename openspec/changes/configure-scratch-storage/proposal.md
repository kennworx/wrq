## Why

The first step of #748 introduces a host scratch path, a job preference and the runner's mount.
Their contracts must distinguish those settings from the volume redirection and lifecycle still to come.

## What changes

- Specify the optional absolute host path and per-job boolean preference.
- Specify the same-path Quadlet mount and the unit restart needed to apply it.
- State that this step alone does not redirect volumes or move durable runner state.

## Capabilities

### Modified capabilities

- `job-file`: accept the scratch preference, defaulting to true.
- `host-config`: accept and report an optional absolute scratch directory.
- `runner-deployment`: mount the configured directory into the runner's Quadlet.

## Impact

Host and job configuration, the config HTTP response, runner deployment and operator instructions.
The pure override builder is not connected to volume creation in this step.
