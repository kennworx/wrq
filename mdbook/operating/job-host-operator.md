# Bring up a job host

Set up each Linux host separately. Run a job directly on the host before connecting it to a pool.

1. **Measure capacity.** Use `lscpu -e`, `free -b`, `lsblk` and `df -h` to check CPU IDs and siblings, visible memory and free disk space. Choose a [CPU reserve and job limits](scheduling.md#cpu-sets-and-quotas) for this host. If you configure a scratch directory, check its mount with `findmnt --target <directory>` and verify it is available at boot and writable by the Podman account.
2. **Set up Podman.** Create a dedicated unprivileged account with subordinate UID/GID ranges, a user systemd session, and cgroup v2 CPU, cpuset, and memory delegation. Enable lingering for it as administrator and run `systemctl --user enable --now podman.socket` as that account. Create a Docker context over SSH to its rootless Podman socket. Check `docker --context <context> info` reaches that account's engine. Create `cargo-registry` and `sccache` with `podman volume create` as the account. `runner-up` creates `wrq-state` and `wrq-config`; leave them to it on first install. The first job with `tools = true` creates `wrq-tools` with the persistent labels.
3. **Pull the images.** Use a checkout of a published commit on `main`. Replace `job2` with your host and Docker context. The runner tag identifies the commit; the model-check tag comes from the same checkout.

   ```sh
   export WRQ_CONTEXT=job2 WRQ_RUNNER_HOST=job2 WRQ_RUNNER_CONTAINER=wrq-runner
   export WRQ_RUNNER_IMAGE="ghcr.io/martynovs/wrq:sha-$(git rev-parse HEAD | cut -c1-7)"
   docker --context "$WRQ_CONTEXT" pull "$WRQ_RUNNER_IMAGE"
   docker --context "$WRQ_CONTEXT" pull "ghcr.io/martynovs/wrq-model-check:$(cat docker.compose/model-check-image-tag)"
   ```

   Set `WRQ_CI_SOCKET` to the account's real socket (`/run/user/<uid>/podman/podman.sock`). TLA+ and Quint share the model-check image. Use the same pins on every eligible host.

   Workflows can use `ghcr.io/martynovs/wrq-job:current` directly. For this repository's own gate, install the approved generic job image with `just ci image` on the fresh engine. Set `WRQ_CI_CPUSET` to the verified general CPU IDs and `WRQ_IMAGE_VERSION` to the workspace version and commit (for example, `export WRQ_IMAGE_VERSION="0.1.0-g$(git rev-parse HEAD)"`). Otherwise the build asks a running service for its version.
4. **Load the host config.** Copy the [host template](https://github.com/martynovs/wrq/blob/main/examples/job-host/host.toml), fill in the measured values and set `WRQ_RUNNER_CONFIG` to that file. Leave `WRQ_RUNNER_HOST_NAME` unset unless you intend to publish the web UI. Configure [forge access](forges-and-ci.md) separately if needed.
5. **Start the service.** Run `just runner-up`. It computes the checker identities from the repo pins, writes `/etc/wrq/host.toml` into `wrq-config`, and generates `~/.config/containers/systemd/wrq-runner.container`. Check the socket, state, config and scratch mounts and the `WRQ_RUNNER_CONTAINER` name. As the Podman account, run the printed `systemctl --user daemon-reload` and service restart commands.
6. **Check the host.** For the generated `serve` unit, use a client with no manager URL configured or exported. Run `wrq --context job2 version --runner` and `wrq --context job2 run gate` from the wrq checkout. Check the version, host and job limits. The first gate installs locked tools and fills the Cargo registry and sccache volumes. Later jobs reuse them.

## Join the isolated pool trial

After the direct check finishes, change the trial host's Quadlet from `Exec=serve` to `Exec=runner --config /etc/wrq/host.toml --host job2` (use that host's pool name). Keep the mounts and environment, then reload and restart the unit.

Follow [Operating a pool](pool-operator.md) to start the manager in a container reachable by Docker exec from each trial host. Use a fresh `WRQ_ROOT` and include only the trial hosts. Match each host's name, Docker context, container, platform and loaded config. Start with container jobs only.

From the project checkout, run the trial gates in a fresh shell using a separate client config. Replace the example context, container, and URL with the **trial manager's** values, not a job host's:

```sh
unset WRQ_URL WRQ_CONTEXT WRQ_CI_DOCKER_CONTEXT WRQ_RUNNER_CONTAINER
mkdir -p tmp
XDG_CONFIG_HOME=$(mktemp -d "$PWD/tmp/wrq-trial-client.XXXXXX") && export XDG_CONFIG_HOME || exit 1
wrq config set context trial-agents
wrq config set runner wrq-trial-manager
wrq config set url https://wrq-trial.example.test
wrq config show
wrq hosts
```

Check that `wrq config show` reports the trial URL and that `wrq hosts` lists only the trial hosts, all up. Stop on any mismatch; an HTTP URL takes precedence over the Docker context for submission. In that same shell, run `wrq run gate` and confirm placement from the finished job's host field.

## Deploy to one host at a time

Check the ledger format before deploying. For a combined service or pool
running an older schema, use the [offline cutover](pool-operator.md#switching-from-an-older-database-format)
instead of restarting against the old state volume.

Target each engine separately with its `WRQ_CONTEXT`, `WRQ_RUNNER_HOST`, `WRQ_RUNNER_CONTAINER`, and state-volume name. `just runner-deploy` switches a **combined** service only; it does not fan out. For a standalone runner, repeat the pull commands above from the target checkout.

When checker pins change, pull the [model-check image](../using/model-checking.md) on each eligible engine before switching. Block model-job submissions at their sources and drain jobs on the old pins. A queue hold alone does not block submissions.

Follow the [guarded pool restart procedure](pool-operator.md#upgrades-and-config-changes). If checker identities changed, stage the host config with `just runner-up` from the new checkout and new `WRQ_RUNNER_IMAGE`, then restore `Exec=runner` in the regenerated unit before reloading it. Otherwise, set the existing Quadlet's `Image=` to the new runner image. For a checker-pin change, stage copies of the intended host configs at the manager and upgrade it with a matching build from the same pinned checkout. Use matching client builds too. Restarting the old manager with new configs is not enough: it validates Quint identities against its compiled-in Quint and Apalache pins.

Before releasing the hold, run `docker --context job2 exec wrq-runner wrq version --long` to confirm the intended build on that host, and verify the host is up in the manager's Hosts view. In pool mode `wrq version --runner --long` checks the manager, not the rebuilt host. For a pin cutover, verify the manager and client builds, and each eligible runner's build, loaded config, and pinned images while the hold is still in place. Release the queue hold for a controlled check of each affected model kind through the updated manager with a matching client. Keep all other model-job submissions blocked until those checks pass.

The pool guard refuses a runner restart if it detects active CI jobs that would lose their filtering sockets. Do not bypass it.

## Elastic cloud hosts and spot preemption

Elastic VMs (such as GCE Managed Instance Group spot instances) run both `wrq-runner.container` and `wrq-watchdog.container`. [Bind the lease directory](pool-operator.md#placement-leases-and-independent-expiry) when provisioning a new VM so placement leases are enforced even if it is preempted or loses connectivity:

- **Fenced placements with `rerun_on_loss = true`:** when a spot VM disappears, `ElasticReconciler` marks the host `lost` and deletes the terminated instance via `deleteInstances`, while keeping the host record in the pool until `contact_tick` completes placement take-back after the lease and grace window. The job requeues as a fenced successor on an eligible replacement host, and the dead VM is then cleanly departed (revoking its iroh identity and pruning its retired placements).
- **Unleased placements or `rerun_on_loss = false`:** after contact grace expires, the job ends as `error: host lost` and is not automatically rerun.

### Cold-start image prefetch (deferred pending E2 measurement)

Boot-time prefetch of pullable job images (such as `ghcr.io/martynovs/wrq-job:current`) is intentionally not enabled yet: per `openspec/changes/plan-multi-site` (E2 / E7), live GCE first-job cold-start timings have not been measured on a provisioned cloud VM yet. Once E2 records baseline cold-start timings on GCE, enable boot-time image prefetch only if pull latency materially dominates VM boot and container startup.
