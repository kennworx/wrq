## Why

The GitHub CI port needs `gate/main` evidence on the exact pushed commit before the repository moves (#1594, part of #1568).

## What Changes

- Add the GitHub workflow beside the unchanged Forgejo workflow.
- Publish through GitHub's statuses API using the job token instead of a repository secret.

## Capabilities

### New Capabilities

- `github-main-gate-publisher`: Exact-commit gate evidence on GitHub.

## Impact

GitHub Actions and operator documentation. No live setup or change to the status reader.
