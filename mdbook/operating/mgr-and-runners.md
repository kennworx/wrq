# Manager ↔ Runner & Iroh Setup

A `wrq` pool has one **manager** (`wrqd manager`, also accepted as `wrqd coordinate`) and any number of execution hosts running `wrqd runner` (plus `wrqd watchdog`, also accepted as `wrqd placement-expiry`). Runners always connect **outbound** to the manager, self-registering their CPU layout, memory, platform, and allowed job kinds without requiring a manager restart.

## Transport modes

`wrq` supports three runner transports depending on where the host lives:

| Mode | Wire protocol | When to use | Auth |
|---|---|---|---|
| **LAN QUIC** (`--manager <ip:port>`) | Direct UDP QUIC (`noq`, TLS 1.3) | Hosts on the same LAN / VLAN as the manager | Shared token (`--auth-token-file` or OpenBao) + optional `--manager-cert-sha256` pin |
| **Iroh QUIC** (`--manager-iroh <id>`) | `iroh` QUIC on ALPN `wrq/runner/1` | Remote, NAT'd, or cloud VMs (e.g. GCE Spot) | Mutual Ed25519 `EndpointId` + shared token (or cloud enrollment JWT) |
| **Local socket** (`runner.sock`) | Async Unix domain socket | Co-located manager + runner or local Docker context | Host filesystem / SSH context |

## How the manager ↔ runner link works

1. **Handshake (`Hello` → `Welcome`):** When a runner connects, it opens a bidirectional stream and sends `Hello` containing its host label, auth token (or cloud enrollment credential), CPU/memory `HostConfig`, platform, and capabilities. The manager authenticates the runner, binds it to its host slot, and replies with `Welcome`.
2. **Manager → Runner RPCs:** The manager opens streams to dispatch placement preparations, launch authorizations, status observations, cancellations, lent-pool reclaim moves, and `runner-info` polls (which carry the manager's current protected queued build keys for image sweeps).
3. **Runner → Manager telemetry:** In parallel, the runner pushes sequenced telemetry batches (`RunnerTelemetryBatchV1` containing cgroup CPU/memory samples and pool load) and receives `ManagerTelemetryAckV1 { ack_seq }`.
4. **Async accept (`runner.sock`):** For local Unix-socket runners, the manager uses an async `tokio::net::UnixListener` driven by the sans-IO `RunnerAcceptState` state machine in `wrq-core`, dispatching connection bursts up to its concurrency bound immediately without tick-delay starvation and draining in-flight handlers cleanly on shutdown.

#### `cluster.runner-accept`

The manager's runner socket accepts concurrent connection bursts asynchronously up to its concurrency bound without tick-delay starvation, and drains in-flight handlers cleanly on stop.

## Setting up LAN QUIC (manager ↔ runner)

### 1. Create the shared runner token

Generate a random secret on the manager and store the same value as a Podman secret on the manager and every runner host:

```sh
# On the manager:
openssl rand -hex 32 | podman secret create wrq-runner-token -

# On each runner host (using the same token value):
printf '%s' "$WRQ_RUNNER_TOKEN" | podman secret create wrq-runner-token -
```

You can also store the token in OpenBao and pass `--auth-token-openbao secret/wrq/runner#token` (or `WRQ_RUNNER_QUIC_TOKEN_OPENBAO`) instead of a secret file.

### 2. Start `wrqd manager` on the manager

In `~/.config/containers/systemd/wrq-coordinate.container`:

```ini
[Container]
ContainerName=wrq-mgr
Image=ghcr.io/martynovs/wrq:latest
Entrypoint=wrqd
Exec=manager --listen-runners 0.0.0.0:9443 --auth-token-file /run/secrets/wrq-runner-token
Environment=WRQ_ROOT=/var/lib/wrq
Volume=wrq-mgr-state:/var/lib/wrq
Volume=%h/.config/wrq:/etc/wrq:ro
PublishPort=9443:9443/udp
Secret=wrq-runner-token,type=mount,mode=0600
```

Pass `--pool /etc/wrq/pool.toml` if you also configure static hosts, elastic groups, `[iroh]`, or `[[peers]]`.

### 3. Start `wrqd runner` (and watchdog) on each job host

In `~/.config/containers/systemd/wrq-runner.container`:

```ini
[Container]
ContainerName=wrq-runner
Image=ghcr.io/martynovs/wrq:latest
Entrypoint=wrqd
Exec=runner --config /etc/wrq/host.toml --host job-host --manager 192.0.2.10:9443 --auth-token-file /run/secrets/wrq-runner-token
Environment=DOCKER_HOST=unix:///var/run/docker.sock
Environment=WRQ_ROOT=/var/lib/wrq
Environment=WRQ_CGROUP_ROOT=/host-cgroup
Volume=%t/podman/podman.sock:/var/run/docker.sock
Volume=wrq-state:/var/lib/wrq
Volume=%h/.config/wrq:/etc/wrq:ro
Volume=/sys/fs/cgroup:/host-cgroup:ro
Secret=wrq-runner-token,type=mount,mode=0600
```

Pair it with `wrq-watchdog.container` (`Exec=watchdog --state-dir /var/lib/wrq/placement-expiry`) so placement leases are enforced even if `wrq-runner` crashes.

## Setting up Iroh for remote or cloud runners

Use `iroh` when a runner sits behind NAT, on a cloud VM, or outside the manager's LAN. Both the manager and every iroh runner have a persistent Ed25519 key pair whose public key is their `EndpointId`.

### 1. Configure `[mgr]` and `[iroh]` in `pool.toml` on the manager

```toml
[mgr]
# Mode-0600 Ed25519 private key (created automatically on first start if missing).
key_file = "/var/lib/wrq/mgr.key"

[iroh]
# "default"  -> iroh's public relay servers for NAT traversal
# "https://relay.example.com" -> self-hosted iroh relay URL
# "disabled" -> direct/local addresses only (tests)
relay = "default"

# Static remote host authenticated by its runner EndpointId:
[[hosts]]
name = "gce-1"
config = "/etc/wrq/gce-1.toml"
endpoint_id = "<runner-64-hex-endpoint-id>"
```

When `wrqd manager --pool /etc/wrq/pool.toml` starts, it logs the manager's public `EndpointId` (its **manager identity**). You can also print it without modifying the key via `wrq mgr id --pool /etc/wrq/pool.toml`.

### 2. Start the remote runner with `--manager-iroh`

```sh
wrqd runner \
  --config /etc/wrq/host.toml \
  --host gce-1 \
  --manager-iroh <manager-64-hex-endpoint-id> \
  --iroh-key-file /var/lib/wrq/runner-iroh.key \
  --iroh-relay default \
  --auth-token-file /run/secrets/wrq-runner-token
```

Environment variable equivalents: `WRQ_MANAGER_IROH`, `WRQ_IROH_KEY_FILE` (defaults to `$WRQ_ROOT/runner-iroh.key`), `WRQ_IROH_RELAY` (defaults to `"default"`), `WRQ_ENROLLMENT_CREDENTIAL_FILE`, and `WRQ_RUNNER_QUIC_TOKEN_FILE`.

- On first boot, the runner atomically creates a mode-`0600` key file at `--iroh-key-file` if absent and logs `wrq: runner iroh endpoint identity <id>`.
- **Static remote hosts:** copy that `<id>` into `endpoint_id = "..."` under `[[hosts]]` in `pool.toml`. The manager verifies the authenticated `EndpointId` matches the claimed host before accepting `Hello`.
- **Elastic cloud hosts:** pass `--enrollment-credential-file` (e.g. a GCE instance identity JWT) so the manager verifies the VM against the matching `[[elastic]]` group and enrolls its `EndpointId` dynamically.
- **Self-hosted relay:** set `relay = "https://relay.example.com"` under `[iroh]` on the manager and `--iroh-relay https://relay.example.com` on runners; `wrq` attaches the relay URL to bare `EndpointAddr`s on dial so no external DNS lookup is required.

## Fenced placement leases and host loss

When a runner goes silent or a spot VM is preempted, the manager must never open duplicate capacity on that host while old containers could still be running:

- **Placement lease:** a durable, renewable grant from the manager to a lease-capable runner for one attempt. The host-local **placement expiry enforcer** (`wrq-watchdog`) enforces the deadline independently of `wrq-runner` and records stop proof only after the container engine confirms the attempt's containers no longer exist.
- **Placement take-back:** after the last issued lease plus post-expiry grace (or after an unlaunched preparation expires), the attempt ends `error: host lost` by default. Jobs opted into `rerun_on_loss = true` instead requeue under a fresh attempt identity as a **fenced successor** while the old host's reservation stays held until cleanup proof arrives.

#### `cluster.placement-lease`

Fenced placement leases bound execution on silent or preempted hosts; after lease expiry and grace, opted-in `rerun_on_loss` jobs requeue as fenced successors while holding the old host's reservation until cleanup proof.

- **Legacy host loss & contact replay:** on hosts without fenced leases, a running job stays `lost contact` until either a runner reply or an expiry tick wins (processing order breaks ties). A returning host with unresolved shared capacity takes no new placements until observation or recovery proves the attempt ended and was cleaned up.

#### `cluster.host-contact`

Host-loss tracking and contact replay settle silent hosts deterministically without opening duplicate capacity before the owning runner proves cleanup or non-start.

## Elastic hosts and scale-in drain

Elastic groups (`[[elastic]]` in `pool.toml`) provision cloud VMs on demand when unmet queue wait exceeds `scale_out_after_secs` and drain them after `idle_secs` (bounded by `min_hosts`, `max_hosts`, and `max_host_hours_per_day`). Draining immediately blocks new placements and refuses VM removal while any admitted or cleaning-up attempt remains.

#### `cluster.elastic-scale`

Draining an elastic host blocks new placements immediately and refuses scale-in removal while any admitted or cleaning-up attempt remains on that host.

## Image builds, sweeps, and hygiene

`wrq-runner` builds declared base images and Compose images (`localhost/wrq-build/<instance>:<key>`) and runs periodic **image sweeps** to keep host disk and image counts bounded without ever deleting an in-use or queued image:
- **Fail-closed remote protection:** the manager attaches its protected queued build keys to `runner-info` polls. Standalone runners store that snapshot with a 60-second staleness expiry and fail closed (skipping removal of prepared build images) whenever keys are absent, unresolved, or stale.
- **Delete reservations:** before issuing a delete, the sweep writes a durable **image sweep reservation**. A failed or lost delete reply blocks new claims and retries for that image ID until engine quiescence is confirmed.
- **Hygiene reporting:** runners report total images, `wrq.managed=true` count, dangling count, and keep reasons; exceeding `image_count_warn` surfaces a warning in `wrq status` and the Hosts UI without blocking admission.

#### `cluster.image-sweep`

Scheduled image sweeps and one-time cleanups protect active, claimed, and manager-synced build keys fail-closed (expiring stale remote snapshots) and retain reservations on failed deletes.
