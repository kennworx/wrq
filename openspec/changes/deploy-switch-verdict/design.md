## Design

Before publishing the built image's executable, compare its manifest schema fact with the running executable's fact and read the one-minute load from the runner host. Read the optional `deploy_max_load` key from the mounted host config, defaulting to 20. The pre-check does not modify the queue or the volume's version inventory.

Use the same Docker context and container for the local version probe and reload. The service's local version answer and PID 1's executable must both affirm handover; a startup report does not establish that capability. The restart-only refusal leaves rollout to the operator. `--force` overrides deploy pre-checks only.

Send a target-bound reload once, allowing time for the binary compatibility check. The service refuses before scheduling any switch if normal selection would choose a different version. Before publication, require the service to reject a targetless request as missing a target. An older service rejects the verb itself; that refusal prevents publication even with `--force`. Never retry with unqualified reload. A lost reply is not evidence of rejection.

Match readiness and startup evidence to the placed version. Report progress only after watching the same live process and start token advance, using the launcher's effective stall window. Observe `failed` and `bad` even when the runner container cannot be probed, via a read-only volume probe. A deploy deadline ends observation, not the service or its startup watchdog.
