## Context

Admission runs at the coordinator; a pool runner can start a CI job without opening the coordinator's store. The runner keeps a per-job record of the ledger's effective cpuset. Production admission still does not lend CPUs to CI; only fixtures exercise the new move mechanism.

## Goals / Non-Goals

Place every Docker-compatible container create from one-job, without buffering other bodies. Synchronize create with reclaim and growth. No admission, quota, or rollout change, and no new daemon authorization boundary.

## Decisions

- Bind one Unix socket per CI job. Mount its containing directory read-only so a surviving one-job can reconnect to a replacement socket after wrq restarts; in-flight requests do not survive the restart. Only the socket is exposed in the directory. Translate through the runner container's mounts when the host and runner paths differ.
- Read the ledger's published placement **inside each create call**, after reading and validating the request body and before forwarding to the engine. Never fall back to an unpinned create. A per-job lock covers placement read through the engine's create reply, and CPU publication through the last container update. The socket adds a task owner label, separate from cleanup labels. A move defers while a create holds the lock, without imposing a deadline on create. A marker written before sending a create or cpuset update fences CPU moves across restart if the engine reply is lost.
- Reconcile the attempt before rebinding its socket. A failed rebind is reported for that job and retried during maintenance without preventing other recovery. Prune abandoned socket directories only when no socket is registered, no attempt directory exists, and Docker confirms no job containers remain.
- Use HTTP/1 streaming for other requests, including upgraded connections for exec. The filter is for placement; the upstream daemon still authorizes operations. Reject an explicit cpuset, privileged creates, and explicit host network, PID, IPC, UTS, user and cgroup namespace modes. Privileged execution can invalidate placement assumptions; host namespace sharing is outside the ordinary CI container contract. Leave unrelated Docker options alone.

## Risks / Trade-offs

The socket is not a sandbox: it passes other Docker operations through. Already-started one-jobs with the old mount keep it until they finish.
