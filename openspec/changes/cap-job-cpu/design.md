## Design

An opt-in Unix socket talks to the Podman account's host helper. The helper accepts only the fixed wrq slice namespace and checks ownership before stopping an empty slice. It verifies `cpu.max` before acknowledging creation. The attempt directory retains the name before requesting the slice, so cleanup can retry after a restart or lost reply. Compose and the Forgejo filtering socket both use that parent without changing child caps or placement. The CPU meter remains measured usage, not a clipped value.
