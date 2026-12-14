## Why

Issue #171: the specs went red under `openspec validate --all --strict` four times in a few days (#80, #99, #110, #169),
each time found by a Worker who happened to have the CLI, each time costing a "Fix main" Job. The CI image had no
Node and no OpenSpec CLI, so the gate passed without the validation.

## What Changes

- The CI image carries Node and the OpenSpec CLI at the version in `just/deps/openspec.version`, installed at image build
  time (`.forgejo/ci-image/Dockerfile`, build argument `OPENSPEC` of `just ci image`); image revision `1.99.1-3`.
- `just gate` and `just ci gate` run the step `openspec` (`just/scripts/openspec-check.sh`) after `lock`:
  `openspec validate --all --strict`, failing when the CLI is missing or nothing was validated, with each failed
  item's issues as error lines under the step.
- Output case `gate.fail-openspec` and `just/tests/openspec-test.sh` (a deliberately broken fixture spec).

## Capabilities

### Modified Capabilities
- `ci-runs`: the gate validates every spec and change strictly.

## Impact

`.forgejo/ci-image/Dockerfile`, `just/deps/openspec.version`, `just/deps/ci-image-tag`, `.wrq.toml`, `just/scripts/ci-run.sh`, `justfile`,
`just/scripts/openspec-check.sh`, `just/tests/openspec-test.sh`, `just/scripts/ci-checks.sh`, `just/lib/ci-report.awk`, `just/tests/ci-output-cases/`,
`just/README.md`, `AGENTS.md`, `.bosun/briefs/dev.md`.

## Non-goals

The ruex repository, and a network fetch of the CLI at run time.
