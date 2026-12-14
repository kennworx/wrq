## Context

Forgejo starts task containers outside the one-job's Compose project. Their wrq labels identify their job, host and runner. The independent sampler already retains readings by container id.

## Decisions

CI container control finds the task's labelled containers, changes their cpuset and CPU quota, freezes or unfreezes them, and reads their latest retained samples. It checks inspected ownership labels, not merely the Docker listing. A task with no matching containers is a no-op. The implementation is independent of future pool callers and Forgejo is the first implementation.

Cleanup remains separate: it uses its existing labels and, for unlabelled Forgejo step containers, name and network. Control and sampling use labels only; changing those step containers' labels or handling is a later step of #962. No new claim is made that unlabelled step containers are controlled or sampled.
