## Decision

Forgejo and wrq settle different things. A reachable one-job reports to Forgejo; wrq reads the task conclusion after cleaning up the containers. A restart can sever an attached Docker exec stream even though recovery can reopen the socket. Preserve a runner interruption in the wrq error when no conclusion is readable.

Loss of contact is not proof that the one-job stopped. Forgejo's public cancel endpoint cancels the whole run, and the configured API token is read-only. Do not use the shared runner registration and a task ID recovered from logs to report for an unfenced runner. Keep wrq's host-lost result final, and direct the operator to Forgejo for cancellation and rerun.

The e2e fixture uses real Forgejo and the pinned runner. The host-loss case advances the coordinator's contact clock without a reply while the real task cannot report; it does not reboot the Docker host.
