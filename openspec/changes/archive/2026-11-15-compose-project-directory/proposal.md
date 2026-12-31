## Why

Issue #71 blocks acceptance check 4: forcing the job tree root as Compose's project directory
breaks the external project's `docker.compose/ci.yml`, its sibling `db.yml`, `.env` and build context `..`.

## What Changes

- Let Compose use the first compose file's directory for every invocation.
- Keep the job file's compose path relative to the job tree root and outputs relative to the
  container's working directory.
- Name the allowed Compose volume keys when a persistent volume declaration is refused.
- Refuse `include` explicitly: the current validator does not follow included services or mounts.
- Refresh the Compose fixtures and check their real layout through the runner's Compose invocation.

## Capabilities

### Modified Capabilities
- `container-runner`: Compose project directory and persistent volume diagnostics.
- `compose-override`: explicitly refuse includes that cannot be validated.

## Impact

Runner command arguments, core Compose validation, fixtures and regression tests. No dependency,
protocol or job file format changes.
