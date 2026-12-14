## Decisions

Keep the unit restart on the local Podman host and explicitly name the remote
coordinator's Docker context and container. Ask that coordinator for the
target pool host's configured address, then use its Docker client to verify the
address resolves to the same local container ID. Keep the coordinator pinned
by container ID throughout the guard.

Reuse the durable manual hold and active-job check. Scope the ledger check to
the selected host, including admissions still starting, and also check local
containers for one-jobs the coordinator has already ended as host lost. Never
release the hold. Require a distinct local container at the configured address
that returns its original runner identity when probed from the coordinator's
container with the coordinator's protocol, under the original hold. The
operator verifies the new build and config.
