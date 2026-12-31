## Why

Issue #327 (owner order, 2026-11-18): the wrq runner must serve all repositories, not a list. The poll asks
one repository route per listed repository with a repository owner's token, and the runner is registered for
one repository, so every new repository needs a config edit and a new registration. Forgejo 16.0.6 has the
instance level: `GET /admin/actions/runners/jobs` lists the waiting jobs of every repository (token of a site
administrator, scope `read:admin`), and an instance runner takes them.

## What Changes

- `[forgejo] scope` is `"repositories"` (the default; today's behaviour) or `"instance"`. `repositories` is
  required for the first and refused for the second, each refusal naming `forgejo.repositories`.
- The instance scope makes one request per interval to the admin route. The job record names its repository
  by id only, so the job's source is `repo-<id>`; the one-job needs only the handle, so its config, labels and
  sizing do not change.
- The job-host example config and the operator guide ("Forgejo CI through wrq") use the instance scope and name
  what the owner creates: a site administrator's `read:admin` token and an instance runner registration.

## Capabilities

### Modified Capabilities
- `forgejo-poller`: the instance scope polls the admin route.
- `host-config`: the `forgejo` table's `scope` and its agreement with `repositories`.

## Impact

`crates/wrq-core/src/host_config.rs`, `crates/wrq-coordinator/src/{forgejo,forgejo_ci}.rs`,
`examples/job-host/host.toml`, the operator guide.
