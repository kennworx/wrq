## Why

A host can configure scratch storage, but disposable Compose volumes still use the container
daemon's graph root. This step wires preparation and cleanup into container attempts.

## What changes

- Prepare instance-scoped directories for disposable Compose volumes and use them as bind devices.
- Release the directories at normal end, cancellation and failed start.
- Preserve external and persistent volumes and the job's scratch opt-out.

## Capabilities

### Modified capabilities

- `container-runner`: prepare and release scratch-backed disposable volumes.

## Impact

Runner configuration and attempt lifecycle change. Orphan sweeping, client status and wrq's own
CI target volume are follow-up steps of #748.
