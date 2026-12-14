## Why

The runner registration the owner holds from Forgejo is the runner's connections format (`server.connections` with `url`, `uuid`, `token`), not the `.runner` JSON that `forgejo-runner register` writes and wrq mounted (#412). The owner cannot be asked to convert a credential, and the long `register` command blocked Forgejo CI for days. Run in the pinned image (`code.forgejo.org/forgejo/runner:13.2.0`), `one-job` reads both `.runner` and `server.connections` of its config, each alone as the one connection, and refuses both together ("server connection conflict").

## What Changes

- wrq detects the format of the registration secret: the `.runner` JSON is copied to `/data/.runner` as before; the connections YAML is merged into the generated config as its only connection, with the labels wrq's `job_label` and `cpu-N` / `mem-N` profiles name (`<label>:docker://<job_image>`), and is not copied as `.runner`. A malformed file is refused with its line; no error shows a value.
- The config of the connections format holds the runner token, so it stays a private file and is removed once the container has its copy.
- A host config key `[forgejo] job_image`, the image those labels run a task in.
- `wrq forgejo check` reads the two secrets as the poll does, says the registration's format, instance and uuid, and asks the admin waiting-jobs route with the API token: `ok` or Forgejo's error.
- `docs/pve-operator.md`: the owner's steps shrink to two secrets and the check.

## Capabilities

### New Capabilities

- `forgejo-check`: the command.

### Modified Capabilities

- `forgejo-ci-job`: both registration formats; the token's place.
- `host-config`: the `forgejo.job_image` key.

## Impact

`wrq-core` (`ForgejoConfig`), `wrq-coordinator` (`forgejo_registration`, `forgejo`, `forgejo_job`, `forgejo_ci`, `forgejo_check`), `wrq-cli`, the operator docs and the example config. A snapshot saved before the key reads the default image; a request saved before it has no labels.
