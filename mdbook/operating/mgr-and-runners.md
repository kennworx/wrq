# Manager ↔ Runner & Iroh Setup

A `wrq` pool has one **manager** (`wrqd manager`, also accepted as `wrqd coordinate`) and execution hosts running `wrqd runner` plus `wrqd watchdog` (also accepted as `wrqd placement-expiry`). QUIC runners connect **outbound**. For a pool using Docker contexts instead, see [Operating a pool](pool-operator.md#configure-the-pool).

## Transport modes

`wrq` supports three runner transports depending on where the host lives:

| Mode | Wire protocol | When to use | Auth |
|---|---|---|---|
| **LAN QUIC** (`--manager <ip:port>`) | Direct UDP QUIC (`noq`, TLS 1.3) | Hosts on the same LAN / VLAN as the manager | Shared token (`--auth-token-file` or OpenBao) + optional `--manager-cert-sha256` pin |
| **Iroh QUIC** (`--manager-iroh <id>`) | `iroh` QUIC on ALPN `wrq/runner/1` | Remote, NAT'd, or cloud VMs (e.g. GCE Spot) | Mutual Ed25519 `EndpointId` + shared token (or cloud enrollment JWT) |
| **Local socket** (`runner.sock`) | Async Unix domain socket | Co-located manager + runner or local Docker context | Host filesystem / SSH context |

## How the manager ↔ runner link works

A QUIC runner opens a bidirectional stream and sends `Hello` with its host label, credential, CPU and memory layout, platform, and capabilities. The manager replies with `Welcome`. It opens streams for preparation, launch, observation, cancellation, lent-pool reclaim and `runner-info` polls.

#### `cluster.runner-register`

The manager registers an authenticated QUIC runner in a live pool without a restart. Reconnecting replaces the connection for that host without redirecting requests for other hosts.

When the manager listens for LAN QUIC or Iroh connections, it uses that transport for every runner, including hosts listed in `pool.toml`. If a runner disconnects, requests to that host fail until it reconnects. The manager never retries them through a Docker context.

#### `cluster.runner-auth`

LAN QUIC rejects an invalid shared token or incompatible protocol version. A runner configured with `--manager-cert-sha256` refuses a manager whose certificate does not match the pin.

#### `cluster.runner-telemetry-replay`

After reconnecting, the runner replays buffered telemetry only after the manager's acknowledged sequence number. The manager acknowledges `RunnerTelemetryBatchV1` batches with `ManagerTelemetryAckV1 { ack_seq }`.

#### `cluster.runner-accept`

The runner's local `runner.sock` accepts concurrent requests up to its concurrency limit without waiting for a service tick. On shutdown it drains in-flight handlers.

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

#### `cluster.runner-token`

For an OpenBao KV v2 token source, wrq reads the selected field (`token` by default) and refuses a missing field or failed lookup.

### 2. Start `wrqd manager` on the manager

In `~/.config/containers/systemd/wrq-manager.container`:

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

[Bind the lease directory and start the watchdog](pool-operator.md#placement-leases-and-independent-expiry)
so placement leases are enforced even if `wrq-runner` crashes.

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
- **Static remote hosts:** copy that `<id>` into `endpoint_id = "..."` under `[[hosts]]` in `pool.toml`.
- **Elastic cloud hosts:** pass `--enrollment-credential-file` with a VM identity credential such as a GCE instance identity JWT.
- **Self-hosted relay:** set `relay = "https://relay.example.com"` under `[iroh]` on the manager and `--iroh-relay https://relay.example.com` on runners.

#### `cluster.runner-iroh`

A static iroh runner must present the configured `EndpointId` for the host named in `Hello`, a valid token and a compatible protocol version.

#### `cluster.runner-relay`

When dialing a bare iroh address, wrq adds the configured custom relay URL. An address that already specifies a relay keeps it.

#### `cluster.runner-enrollment`

The manager enrolls a new elastic host only with a valid credential for its group. The group's platform, capacity and allowed job kinds override the runner's claims.

#### `cluster.runner-binding`

An enrolled VM and its `EndpointId` stay bound across manager restarts. The manager rejects conflicting bindings and revokes access when the VM departs.

## Fenced placement leases and host loss

A placement lease gives one attempt a renewable execution deadline. The independent watchdog enforces it even if the runner crashes. See [Placement leases and independent expiry](pool-operator.md#placement-leases-and-independent-expiry) for setup and timing.

#### `cluster.placement-lease`

After the last issued lease plus grace, or loss of an unlaunched preparation, the manager takes back the attempt without freeing the old host's reservation. Only jobs with `rerun_on_loss` can get a new fenced attempt.

#### `cluster.host-contact`

For an unleased attempt, the first event processed wins: a runner answer restores observation, while an expiry tick at or after the grace deadline makes `host lost` final. Silence alone never authorizes a rerun.

See [Host loss and recovery](state-and-restarts.md#host-loss-and-recovery) for grace-period ordering, retained reservations, and what happens after a host reboots.

## Elastic hosts and scale-in drain

Configure VM groups under `[[elastic]]` in `pool.toml`.

#### `cluster.elastic-demand`

The manager scales out for unmet demand after `scale_out_after_secs`, counting booting VMs toward the target and respecting `min_hosts`, `max_hosts` and `max_host_hours_per_day`.

#### `cluster.elastic-idle`

The manager drains surplus VMs after `idle_secs`. If demand returns before deletion, it can return a draining host to service instead of creating another VM.

#### `cluster.elastic-scale`

Draining an elastic host blocks new placements immediately and refuses scale-in removal while any admitted or cleaning-up attempt remains on that host.

## Image builds, sweeps, and hygiene

`wrq-runner` builds declared base images and tags each prepared Compose image by runner instance and build key. For manual cleanup, see [Runner maintenance](runner-maintenance.md#clean-up-job-images-on-a-single-host).

#### `cluster.image-sweep`

Scheduled sweeps keep images in use, claimed images and protected builds. A standalone runner skips prepared build removal when the manager's queued build keys from `runner-info` are missing, unresolved or more than 60 seconds old.

#### `cluster.image-reservation`

Before deleting an image, the runner reserves its ID. If the result is uncertain, that reservation blocks new claims and further deletes even after restart until engine quiescence is confirmed.

#### `cluster.image-hygiene`

The runner reports unique image counts, including managed and dangling images, removals and reasons for keeping images. It warns when the total exceeds `image_count_warn`.

The warning appears in `wrq status` and the Hosts UI without blocking admission.
