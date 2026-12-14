# A Compose job with a database

[`examples/ruex-shaped/`](../examples/ruex-shaped/) is the supported adaptation of
a project like ruex. It is independent of the ruex repository. The shape comes
from the [stored Compose fixtures](../crates/wrq-core/tests/fixtures/README.md);
the work is a small SQL query, cache writes and a declared `result.txt` output.

Both the job and its database use `mirror.gcr.io/library/postgres:17-alpine`.
It pulled successfully on pve on 2026-11-16. This is real PostgreSQL with `psql`
and `pg_isready`, obtained from the mirror because Docker Hub times out from pve.
The job's image is built from this repository's own Dockerfile, copying its own
script; it uses no ruex image or executable. wrq's gate continues to run in wrq's
own pinned CI image.

With a running coordinator, make the example its own Git project and submit it
(from this repository's root):

```sh
mkdir -p tmp
cp -R examples/ruex-shaped tmp/ruex-shaped
git -C tmp/ruex-shaped init
cd tmp/ruex-shaped
wrq run gate
```

The example's job file names paths from its own tree root, so use a separate Git
project rather than submitting it from inside wrq's Git tree.
wrq ships the Git-filtered job tree; the example's `.dockerignore` excludes local
scratch and build output. The test does this with a disposable copy, then uses
the real CLI, coordinator, ledger and runner. It supplies an extra `hold` argument
only to inspect live resources after the work completes; the script's hold has a
finite deadline. Normal `gate` exits immediately after writing its result.

The `env` tables in `.wrq.toml` supply every required Compose variable. No shell
exports or runner environment setup are needed. `SHAPED_RUN = '${WRQ_JOB_ID}'`
gives each submission separate external cache names. For a real cache shared
across submissions, adapt those names to a stable project/checkout identity.
wrq creates the declared external volumes and keeps them after the attempt.
Delete them explicitly when no longer wanted:

```sh
docker volume rm wrq-shaped-registry-<job-id> ruex-target-<job-id>
```

`SHAPED_INPUT` supplies a bind source, `/dev/null`, outside the job tree
on the Docker host (including Docker Desktop's Linux VM). The runner validates
the resolved source before creating resources. A real project may use its host's
socket path instead; the job tree itself must travel as a build context, never
as a bind mount.

The example retains the relevant features of the originals:

| Fixture feature | Supported example and gate evidence |
| --- | --- |
| Nested Compose paths and cross-file `extends` | `docker.compose/ci.yml` extends `db.yml` beside it; the Dockerfile is found through build `context:..`. |
| Healthy database before work | `job-pg` depends on `db` with `condition: service_healthy`; `pg_isready` checks the final TCP server and named database, then the job executes SQL through `db:5432`. |
| Entrypoint arguments plus job command | `[sh, -eu, /work/job.sh, --ruex-shaped]` receives job-file `[gate]` and any extra CLI arguments. The script checks them before work. This adapts ruex's `setpriv... just` without needing its tooling. |
| CPU shares and resource settings | Both services have `cpu_shares: 128` and deliberately different Compose `cpus`/`mem_limit`. Tests inspect disjoint cpusets, one CPU per service, 128 MiB for the job and 256 MiB for db; CPU shares remain 128. |
| External caches and interpolated names | Declared `registry` and `target` keys resolve to separate external names, including `ruex-target-${SHAPED_RUN}`. Tests verify persistent/source labels and retain exactly those volumes. |
| Per-run exchange and database storage | `exchange` and the database's anonymous data mount become labelled per-run volumes and are removed with containers and network. The recorded built job image is also removed. |
| Environment and variable mount source | Each job declares its own `env`; `${SHAPED_INPUT}` resolves to the inspected external bind. |
| Outputs and success | A real SQL result is written to `/work/result.txt`, copied to the attempt's `outputs/result.txt`, and asserted with outcome `passed` and exit 0. |
| Privileged deployment job | `job-dtest` inherits the database job, sets `privileged: true`, and has its own job-file consent. Tests exercise missing declaration, missing host permission, both missing, and acceptance with both. |

`dtest` requires top-level `allow_privileged = true` in the coordinator's host
config and `privileged = true` for its service in the job file. Restart the
coordinator after changing the host config. The supplied pve host config keeps
the switch **off**. Missing consent is refused at submission with one line naming
what is missing. Accepted status names `privileged=job-dtest`. wrq still pins and
limits that service, but **a privileged container can step outside both CPU and
memory limits**. See [privileged jobs](privileged-jobs.md).

The Timescale extension, `setpriv` capability restrictions, sccache, Rust tools,
telemetry settings, larger limits and project-specific commands from the stored
fixtures are image/Compose choices rather than missing wrq features. Use an
appropriate image and keep such settings in the project's Compose file. The
example adapts them to ordinary PostgreSQL and a small script. It needs neither
published database ports nor Timescale. No remaining wrq feature gap is required
by the stored ruex Compose files.

Run the proof on the local Docker:

```sh
just e2e -E 'test(ruex_shaped)'
```

Both tests are in the `e2e` set: the shipped `job.sh` and its Postgres sidecar need a
real engine, so no gate runs them. They need at least Docker CPU ids 0 and 1, Compose
>=2.24.4, GNU `timeout`, and mirror access for a cold pull.
The [acceptance notes](acceptance.md) describe the owner's direct nextest path.

## Forgejo workflow example

For a ruex-style Forgejo gate that can tolerate being frozen, place the label on
the workflow job, not in the host config:

```yaml
jobs:
  gate:
    runs-on: [wrq-ci, cpu-4, mem-8, freeze-ready]
```

Omit `freeze-ready` to keep the gate unfreezable. A gate run with `wrq run`
instead takes its opt-in from `freeze = true` in the job file.
See [Operating a pool](pool-operator.md) for runner labels and the CI freeze cap.
