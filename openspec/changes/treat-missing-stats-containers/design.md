## Decision

After any stats error, inspect the sampled containers. A non-running container or a Docker/Podman missing-object response from inspection confirms that the sample ended with the container. In either case retain previous usage. If inspection reports another failure, return the original stats error unchanged.

## Verification

Test a stats "no such container" response paired with inspection's "no such object" response, along with stopped, running, and unrelated inspection failures. Run the focused sampling test and project gate.
