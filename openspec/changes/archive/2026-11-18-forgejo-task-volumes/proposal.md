## Why

A killed or finished Forgejo one-job left the two volumes its runner made for each task, unlabelled
and uncounted, on the CI host.

## What Changes

- Label the task containers (`container.options --label`) with `wrq.managed`, `wrq.component=ci-task`, `wrq.job` and `wrq.runner`.
- Cleanup selects the task containers by those labels (and, for the unlabelled step container of a `uses: docker://` step, by task name and the job's network), removes them, then removes the runner's volume pair they mounted unless a container outside the labelled set mounts it.
- The claimed-task report names the volumes removed and those retained.

## Capabilities

### Modified Capabilities

- `forgejo-ci-cleanup`: which task resources are removed and how they are found.

## Impact

The literal wish that the volumes themselves carry wrq labels cannot be met: the runner names its volumes
at random and the daemon creates them unlabelled when it creates a container, and Docker cannot label a
volume afterwards.
