# Quick start

Start with a project that has a Compose file and a running wrq manager.
Run the commands below from the project root, with the `wrq` client configured
to reach that manager.

## Define a container job

Add a job to `.wrq.toml`. The `compose` path is relative to the project root,
and `service` names the service that runs the command.

```toml
[jobs.test]
kind = "container"
compose = "docker.compose/test.yml"
service = "job"
command = ["test", "all()"]
cpus = 4
memory = "8GiB"
timeout = "15m"
tools = true
```

Set `tools = true` when the service uses wrq's [shared tools volume](container-jobs.md#shared-tools-volume).
For a complete example with a sidecar, see [A Compose job with a database](compose-db.md).

## Submit and watch

```sh
wrq status
wrq run test
```

`wrq run` submits the job, streams its logs and waits for it to finish. To
return to the terminal immediately, submit instead and use the ID from the
response to attach later:

```sh
wrq submit test --json
wrq ls
wrq wait <id>
```

Use `wrq cancel <id>` to cancel a queued or running job. See
[CLI, MCP & Web UI](client-and-ui.md) for other ways to monitor the queue.

## Run a model check

Declare the job beside its model. For example, put this in `.wrq.toml` next
to `host-contact.qnt`:

```toml
[jobs.model-host-contact]
kind = "quint"
model = "host-contact.qnt"
module = "host_contact"
init = "init"
step = "step"
invariants = ["inv_safety"]
engine = "tlx"
size = "small"
timeout = "10m"
```

Use `submit` and `wait` for TLA+ and Quint jobs. If the check reaches its time
cap with a saved checkpoint, resume it with a larger size:

```sh
id=$(wrq submit model-host-contact --size small)
wrq wait "$id"
wrq tla resume "$id" --size medium
```

The host defines the CPU, memory, disk and time limits for each size. See
[TLA+ and Quint model checking](model-checking.md) for how
to pause, resume or restart from saved inputs.

## Connect CI

Once the manager polls your forge, use the configured job label to send a
workflow through the same queue. For example, with the default `wrq-ci` label:

```yaml
jobs:
  gate:
    runs-on: [wrq-ci, cpu-4, mem-8, priority-high]
    container:
      image: ghcr.io/martynovs/wrq-job:current
```

See [Forges & CI](../operating/forges-and-ci.md) for forge setup, labels and
priority. To set up the machines that run the jobs, start with
[Bring up a job host](../operating/job-host-operator.md) or
[Operating a pool](../operating/pool-operator.md).
