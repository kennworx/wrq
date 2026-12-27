# Bring up a job host

Repeat these steps on each new Proxmox host. Check each host on its own before joining the isolated pool trial. Leave production pve unchanged.

1. **Measure.** On the Linux host, use `lscpu -e`, `free -b`, `lsblk`, `findmnt --target /srv/ci/scratch`, and `df -h` to verify online CPU IDs and siblings, visible memory, and space on the Podman and scratch filesystems. Verify scratch is on the second disk, mounted at boot, and writable by the Podman account. The [template](../examples/job-host/host.toml) records the pve baseline: 0–3 reserved, 4–15 TLA, 16–31 general in the always-on tests pool, 125 GiB with 5 GiB reserved, and container caps of 8 GiB pooled and 64 GiB exclusive. The three model-checking sizes come from the pve example. Do not carry over pve's CPU reserve as policy: measure the first host and get the owner's decision, then use the same approved layout on both hosts if their measurements agree.
2. **Set up Podman.** Create a dedicated unprivileged account with subordinate UID/GID ranges, a user systemd session, and cgroup v2 CPU, cpuset, and memory delegation. Enable lingering for it as administrator and run `systemctl --user enable --now podman.socket` as that account. Create a Docker context over SSH to its rootless Podman socket. Check `docker --context <context> info` reaches that account's engine. Create `cargo-registry` and `sccache` with `podman volume create` as the account. `runner-up` creates `wrq-state` and `wrq-config`; leave them to it on first install. The first job with `tools = true` creates `wrq-tools` with the persistent labels.
3. **Prepare the Quadlet and images.** From a pinned wrq checkout, set these variables for the one host you are provisioning (replace the example name and tag):

   ```sh
   export WRQ_CONTEXT=job2 WRQ_RUNNER_HOST=job2 WRQ_RUNNER_CONTAINER=wrq-runner
   export WRQ_RUNNER_IMAGE=localhost/wrq-runner:initial
   # Use the workspace version from the pinned checkout's Cargo.toml (here, 0.1.0).
   export WRQ_IMAGE_VERSION="0.1.0-g$(git rev-parse HEAD)"
   just runner-image initial
   ```

   Set `WRQ_CI_SOCKET` to the account's real socket (`/run/user/<uid>/podman/podman.sock`). Keep `WRQ_IMAGE_VERSION` set for all image builds on the fresh engine: otherwise the recipes ask a running service for its version. Set `WRQ_CI_CPUSET` to the verified general IDs for the generic job image build. Use `just ci image` to install the already approved generic job image on this fresh engine. Pull `ghcr.io/martynovs/wrq-model-check:<tag>` (or build it locally with `just model-check-image /path/to/pinned-jars`) on **each** host from the same pins; both TLA+ and Quint jobs share that image.
4. **Load the host config.** Copy the template to a local file, replace the measured values, and set `WRQ_RUNNER_CONFIG` to that file. Leave out `[forgejo]` and `WRQ_RUNNER_SECRETS`: pve's current polling setup uses an API token, a runner registration, a private CA file, the `forgejo` network and a `git.pve.local:host-gateway` address override. Do not copy those settings or assume Forgejo will stay on pve. Jobs that fetch from Forgejo must reach and trust its network address. Leave `WRQ_RUNNER_HOST_NAME` unset so the unit does not join pve's page network or publish a page.
5. **Start and check.** Run `just runner-up`. It computes the checker identities from the repo pins, writes `/etc/wrq/host.toml` into `wrq-config`, and generates the account's `~/.config/containers/systemd/wrq-runner.container`. Check the socket, state, config and same-path scratch mounts, and `Environment=WRQ_RUNNER_CONTAINER=wrq-runner` (use the actual container name). As the Podman account, run the printed `systemctl --user daemon-reload` and service restart. For the generated `serve` unit, use a client with no coordinator URL configured or exported and run `wrq --context job2 version --runner` and `wrq --context job2 run gate` from the wrq checkout. Check the version and that the job passed on `job2` with the intended limits. The first gate is slow: it installs locked tools into the host's tools volume and fills the Cargo registry and sccache volumes; later jobs reuse them.

## Join the isolated pool trial

After the direct check finishes, change the trial host's Quadlet from `Exec=serve` to `Exec=runner --config /etc/wrq/host.toml --host job2` (use that host's pool name). Keep the mounts and environment, then reload and restart the unit. Follow [Operating a pool](pool-operator.md) on the **agents machine**: start `wrq coordinate --pool` in a container reachable by Docker exec from the two runner hosts. Give it a fresh, separate `WRQ_ROOT`, entries for only the two new hosts, and copies of their loaded host configs. Match each host's name, Docker context, container, and platform. Start with container jobs only. Do not enroll pve, change its combined service, or copy its ledger into the trial. Follow for the trial and later cutover.

From the project checkout, run the trial gates in a fresh shell using a separate client config. Replace the example context, container, and URL with the **trial coordinator's** values, not a job host's:

```sh
unset WRQ_URL WRQ_CONTEXT WRQ_CI_DOCKER_CONTEXT WRQ_RUNNER_CONTAINER
mkdir -p tmp
XDG_CONFIG_HOME=$(mktemp -d "$PWD/tmp/wrq-trial-client.XXXXXX") && export XDG_CONFIG_HOME || exit 1
wrq config set context trial-agents
wrq config set runner wrq-trial-coordinator
wrq config set url https://wrq-trial.example.test
wrq config show
wrq hosts
```

Check that `wrq config show` reports the trial URL and that `wrq hosts` lists only the two new hosts, both up. Stop on any mismatch; an HTTP URL takes precedence over the Docker context for submission. In that same shell, run `wrq run gate` and confirm placement from the finished job's host field.

## Deploy to one host at a time

Target each engine separately with its `WRQ_CONTEXT`, `WRQ_RUNNER_HOST`, `WRQ_RUNNER_CONTAINER`, and state-volume name. `just runner-deploy` switches a **combined** service only; it does not fan out. For standalone `wrq runner`, set `WRQ_IMAGE_VERSION` from the target checkout as above and build a new `just runner-image` tag on that engine.

When checker pins change, follow [the checker image and pin rollout notes](pve-operator.md#the-checker-images-and-jars): build missing pinned images on each eligible engine before switching. Block model-job submissions at their sources and drain jobs on the old pins as described in the [Quint cutover example](pve-operator.md#cut-over-the-quint-pin-and-image-188). A queue hold alone does not block submissions.

Follow the [guarded pool restart procedure](pool-operator.md#upgrades-and-config-changes). If checker identities changed, stage the host config with `just runner-up` from the new checkout and new `WRQ_RUNNER_IMAGE`, then restore `Exec=runner` in the regenerated unit before reloading it. Otherwise, set the existing Quadlet's `Image=` to the new runner image. For a checker-pin change, stage copies of the intended host configs at the coordinator and upgrade it with a matching build from the same pinned checkout. Use matching client builds too. Restarting the old coordinator with new configs is not enough: it validates Quint identities against its compiled-in Quint and Apalache pins.

Before releasing the hold, run `docker --context job2 exec wrq-runner wrq version --long` to confirm the intended build on that host, and verify the host is up in the coordinator's Hosts view. In pool mode `wrq version --runner --long` checks the coordinator, not the rebuilt host. For a pin cutover, verify the coordinator and client builds, and each eligible runner's build, loaded config, and pinned images while the hold is still in place. Release the queue hold for a controlled check of each affected model kind through the updated coordinator with a matching client. Keep all other model-job submissions blocked until those checks pass.

The pool guard refuses a runner restart while its active Forgejo one-jobs would lose their filtering sockets. Do not bypass it.

## Elastic cloud hosts and spot preemption

Elastic VMs (such as GCE Managed Instance Group spot instances) run both `wrq-runner.container` and `wrq-watchdog.container` (`wrq placement-expiry`) so placement leases are enforced even if the VM is preempted or loses connectivity:

- **Fenced placements with `rerun_on_loss = true`:** when a spot VM disappears, `ElasticReconciler` marks the host `lost` and deletes the terminated instance via `deleteInstances`, while keeping the host record in the pool until `contact_tick` completes placement take-back after the lease and grace window. The job requeues as a fenced successor on an eligible replacement host, and the dead VM is then cleanly departed (revoking its iroh identity and pruning its retired placements).
- **Unleased placements or `rerun_on_loss = false`:** after contact grace expires, the job ends as `error: host lost` and is not automatically rerun.

### Cold-start image prefetch (deferred pending E2 measurement)

Boot-time prefetch of pullable job images (such as `wrq-job`) is intentionally not enabled yet: per `openspec/changes/plan-multi-site` (E2 / E7), live GCE first-job cold-start timings have not been measured on a provisioned cloud VM yet. Once E2 records baseline cold-start timings on GCE, enable boot-time image prefetch only if pull latency materially dominates VM boot and container startup.
