# A Compose job with a database

The self-contained [database example](https://github.com/martynovs/wrq/tree/main/examples/compose-db)
starts a PostgreSQL sidecar, runs a SQL query and writes the result to two
caches and a declared output, `result.txt`. Everything needed to build the job
is in `examples/compose-db/`. Both services use
`mirror.gcr.io/library/postgres:17-alpine`, which supplies `psql` and
`pg_isready`. The job's Dockerfile adds `job.sh`.

## Submit the job

With the client connected to a running manager, run these commands from the
root of this repository. Give the example its own Git root so that the paths
in its job file resolve against the example, not the enclosing checkout:

```sh
mkdir -p tmp
example=$(mktemp -d tmp/compose-db.XXXXXX)
cp -R examples/compose-db/. "$example/"
git -C "$example" init
cd "$example"
wrq run gate
```

wrq sends the Git-filtered job tree. The example's `.dockerignore` excludes
scratch files and build output. `gate` waits for the database to accept TCP
connections, then writes `database-ready` to `/work/result.txt`. The runner
copies it to the attempt's `outputs/result.txt`.

The `env` tables in `.wrq.toml` supply every required Compose variable. No shell
exports are needed. By default, wrq gives `registry` and `target` project-specific
names and keeps the caches across submissions. To find the volumes on the
Docker host, use the ID of the job that **created** them:

```sh
docker volume ls --filter "label=wrq.job=${job_id:?}" --filter label=wrq.persistent=true
```

The test host lists both keys in `[storage].shared_volumes`. Only then does
wrq keep the external names from Compose. In this example `SHAPED_RUN` is the
job ID, so each submission gets separate caches. On a host configured that
way, remove the caches after the job finishes with:

```sh
docker volume rm "wrq-shaped-registry-${job_id:?}" "wrq-shaped-target-${job_id:?}"
```

`SHAPED_INPUT` supplies a bind source, `/dev/null`, outside the job tree
on the Docker host (including Docker Desktop's Linux VM). The runner validates
the resolved source before creating resources. Send the job tree as a build
context, not as a host bind mount.

## What the end-to-end tests check

The tests use a disposable copy of the example and the real CLI, manager,
ledger and runner. They pass `hold` to keep the job alive briefly after the SQL
query so they can inspect its containers. Normal `gate` exits without waiting.

| Compose feature | Expected behavior |
| --- | --- |
| Nested Compose paths and cross-file `extends` | `docker.compose/ci.yml` extends `db.yml` beside it. The build uses `context: ..` and `dockerfile: docker.compose/ci.Dockerfile`. |
| Healthy database before work | `job-pg` depends on `db` with `condition: service_healthy`; `pg_isready` checks the final TCP server and named database, then the job executes SQL through `db:5432`. |
| Entrypoint arguments plus job command | `[sh, -eu, /work/job.sh, --compose-db]` receives the job-file command `gate` followed by any extra CLI arguments. The script checks them before work. |
| CPU shares and resource settings | wrq replaces the Compose `cpus` and `mem_limit` settings. Both containers use the same CPU set (`0-1` in the fixture), a two-CPU quota and a 384 MiB limit. CPU shares remain 128. |
| External caches and interpolated names | Declared `registry` and `target` keys resolve to separate external names, including `wrq-shaped-target-${SHAPED_RUN}`. Tests verify persistent/source labels and retain exactly those volumes. |
| Per-run exchange and database storage | The runner removes the labelled `exchange` and database volumes with the containers and network. It keeps the prepared job image for reuse until an [image sweep](../operating/mgr-and-runners.md#image-builds-sweeps-and-hygiene) removes it. |
| Environment and variable mount source | Each job declares its own `env`; `${SHAPED_INPUT}` resolves to the inspected external bind. |
| Outputs and success | A real SQL result is written to `/work/result.txt`, copied to the attempt's `outputs/result.txt`, and asserted with outcome `passed` and exit 0. |
| Privileged deployment job | `job-dtest` inherits the database job, sets `privileged: true`, and has its own job-file consent. Tests exercise missing declaration, missing host permission, both missing, and acceptance with both. |

`dtest` requires top-level `allow_privileged = true` in the manager's host
config and `privileged = true` for its service in the job file. Restart the
manager after changing the host config. The switch is **off by default**.
Missing consent is refused at submission with one line naming
what is missing. Accepted status names `privileged=job-dtest`. wrq still pins and
limits that service, but **a privileged container can step outside both CPU and
memory limits**. See [privileged jobs](privileged-jobs.md).

To run both tests, follow the [real-engine setup](../development/acceptance.md#tests-on-a-real-engine)
from the wrq repository root. Replace `disposable` with the name of a separate
test engine's Docker context. One test runs a privileged container.

```sh
WRQ_TEST_DOCKER_CONTEXT=disposable just e2e -E 'test(compose_db)'
```

These tests do not run in the regular gate. A `skip:` message means the
wrapper did not find a suitable test context.

## CI workflow example

For a CI gate that can tolerate being frozen, place the label on
the workflow job, not in the host config:

```yaml
jobs:
  gate:
    runs-on: [wrq-ci, cpu-4, mem-8, freeze-ready]
```

Omit `freeze-ready` to keep the gate unfreezable. A gate run with `wrq run`
instead takes its opt-in from `freeze = true` in the job file.
See [Operating a pool](../operating/pool-operator.md) for runner labels and the CI freeze cap.
