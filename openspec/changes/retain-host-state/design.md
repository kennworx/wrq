## Context

Local final facts are not proof that the coordinator settled the attempt. A pool runner has only a snapshot of coordinator state and cannot rule out a concurrent requeue.

## Decisions

- Use the combined coordinator loop and the runner's local admission lock when pruning. Require the job to have ended and the coordinator to have recorded the exact attempt's end. Keep otherwise-forgettable job rows until their local directories are gone.
- Preserve the existing expiration marker and final facts. Checkpoints and backups retain their own rules.
- Measure an unreferenced archive's age from its modification time. The coordinator protects queued inputs; split runners protect local inputs in use.
- A split runner keeps attempt directories rather than trusting a stale snapshot. A build that predates this change rejects the new table, so leave it absent through fallback rollout.
