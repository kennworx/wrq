## Decision

Remove `--project-directory <tree>` from the shared Compose arguments. The absolute first file
already identifies the project directory, and the generated override uses only Compose keys and
container paths. Both config (including persistent volume name resolution) and create/start
must use the same arguments.

Retain the existing validator's declaring-file resolution for `extends` mounts and rejection of
job tree binds. Refuse `include` rather than silently skipping its services, mounts and volumes;
implementing Compose's full include model is outside this directory correction.

Persistent volumes continue to use Compose keys. Docker Compose resolves interpolated external
names before the runner creates volumes. Errors list the valid keys to distinguish them from
the resolved names. Output copying continues to use the inspected container's working directory.

## Verification

Reproduce the failure with the refreshed fixture files in `docker.compose/`, a local `.env`, the
generated override, and the runner's actual command builder. Assert the build context, database,
limits, command, anonymous volume labels and external volume name in `compose config`.
Run a small nested-file container job to verify volume creation under its interpolated name,
output copying and cleanup, and cover invalid volume keys and unsupported includes.
Run failing tests first, targeted nextest, clippy, gate and format; self-review before review.
