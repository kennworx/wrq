## Why

Issue #288 switches Forgejo CI on at pve beside the daemon `forgejo-runner`. The poll asks for waiting jobs with no label filter, so once the `[forgejo]` table exists wrq would start a one-job for every waiting job of `sergey/wrq`, including those the daemon runner serves. The cutover needs wrq to take only the jobs that ask for it (`wrq-ci`), and the runner needs the token and registration as Podman secrets, not files in a volume or the repo.

## What Changes

- A host config key `[forgejo] job_label`: when set, the poll places only waiting jobs whose `runs-on` carries it. Without it nothing changes.
- `just runner-up` mounts the Podman secrets named in `WRQ_RUNNER_SECRETS` into the unit (`/run/secrets/<name>`, mode 0600); with none named the unit is as before.
- `examples/pve/host.toml` gains the `[forgejo]` table (profiles the host can hold, `job_label = "wrq-ci"`, the runner image pin, secret paths) and `docs/pve-operator.md` the secrets, the registration and the cutover and rollback commands.

## Capabilities

### Modified Capabilities

- `host-config`: the `forgejo.job_label` key.
- `forgejo-poller`: the poll takes only jobs with the job label.
- `runner-deployment`: Podman secrets in the unit.

## Impact

`wrq-core` (`ForgejoConfig`), `wrq-coordinator` (`forgejo::poll`), `just/scripts/runner.sh`, the example config, the operator docs and the glossary. A snapshot saved before the key reads as no label.
