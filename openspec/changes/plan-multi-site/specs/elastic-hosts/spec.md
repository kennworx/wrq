## ADDED Requirements

### Requirement: Elastic group configuration
The coordinator pool configuration SHALL support `[[elastic]]` group entries specifying the provider, cloud target (`project`, `zone`, `instance_group`), target `platform`, a `host_template`, allowed `kinds`, sizing bounds (`min_hosts`, `max_hosts`, `scale_out_after_secs`, `idle_secs`), a daily spending cap (`max_host_hours_per_day`), and a file-backed `credentials_file` when a live cloud provider is enabled.

#### Scenario: Load a valid elastic group
- **WHEN** the coordinator loads a pool file containing an `[[elastic]]` group with a valid `platform`, an existing `host_template`, and (when a live cloud provider is configured) an existing `credentials_file`
- **THEN** the group is accepted with `min_hosts <= max_hosts` and the credentials contents stay outside exported status and HTTP views

#### Scenario: Reject invalid sizing bounds or missing provider credentials
- **WHEN** an `[[elastic]]` entry sets `min_hosts` greater than `max_hosts`, omits `platform`, or enables a live cloud provider without `credentials_file`
- **THEN** pool configuration loading fails naming the offending entry and line

### Requirement: Runner link over iroh
Remote and cloud runners SHALL connect to their coordinator over iroh using the coordinator's iroh endpoint id on a dedicated runner ALPN (`wrq-runner/1`, distinct from `wrq/peer/1`) so the coordinator needs no inbound UDP port open to the internet, authenticating with their stable runner endpoint identity (declared on their static `[[hosts]]` entry or bound at enrollment) plus the existing runner token over a configurable relay (default public relays or a self-hosted relay URL), while the existing `noq` QUIC `--manager <IP>:9443` path remains available for local-network runners.

#### Scenario: Runner behind NAT connects by endpoint id
- **WHEN** a runner on a remote network behind NAT starts with the coordinator's iroh endpoint id, its runner endpoint key, and a valid runner token
- **THEN** the coordinator accepts the connection and runs admitted container jobs on that host

#### Scenario: Unknown runner identity or bad token is refused
- **WHEN** a remote runner connects with an unknown runner endpoint identity or an invalid runner token
- **THEN** the coordinator refuses the connection before processing any runner RPC

#### Scenario: Existing IP path coexists during rollout
- **WHEN** local runners connect over `noq` QUIC using `--manager <IP>:9443` while remote runners connect over iroh
- **THEN** both transports operate concurrently without disrupting local hosts

### Requirement: Host enrollment without restart
The coordinator SHALL admit elastic hosts belonging to a configured elastic group at runtime when they present a verified enrollment credential (for GCE: a short-lived Google-signed instance identity JWT from the VM metadata server verified against Google's cached JWKS for `aud`, `exp`, `project_id`, `zone`, and `instance_name`), binding the host's runner endpoint identity to the host name derived from the cloud instance name and persisting group membership across coordinator restart without editing the static pool file.

#### Scenario: Enroll an elastic host at runtime
- **WHEN** a booting elastic host presents a valid GCE instance identity JWT matching the group's project and zone, along with its runner endpoint identity
- **THEN** the coordinator binds that runner endpoint identity to the instance name using the group's `host_template` without restarting
- **AND** a subsequent coordinator restart retains the enrolled host and its bound runner endpoint identity in the pool

#### Scenario: Refuse an invalid credential, mismatched identity, or departed host
- **WHEN** an unenrolled host presents an expired, mis-signed, or wrong-project/zone JWT, an enrolled host reconnects with a different runner endpoint identity, or a host has cleanly departed
- **THEN** the coordinator refuses enrollment or connection and places no job on that host

### Requirement: Drain before removal
Before removing an elastic host, the coordinator SHALL transition it to draining so it accepts no new placements, and SHALL mark it removable only when zero active attempts, zero unsettled placements, and zero pinned checkpoints remain on that host.

#### Scenario: Draining host receives no new placements
- **WHEN** an elastic host enters the draining state while a job is queued
- **THEN** the coordinator does not place new jobs on that host
- **AND** running attempts on that host continue until completion

#### Scenario: Host with active work cannot be removed
- **WHEN** a draining elastic host still holds an active attempt, an unsettled placement, or a pinned checkpoint
- **THEN** the coordinator does not transition the host to removable or invoke provider deletion

### Requirement: Container-only default for elastic hosts
Elastic groups SHALL default `kinds` to `["container"]` so pinned `tla` and `quint` checkpoints are not placed on ephemeral VMs unless explicitly opted in per group.

#### Scenario: Default group rejects model checks
- **WHEN** an elastic group omits `kinds` and a `tla` or `quint` job waits in the queue
- **THEN** the coordinator does not count that job toward elastic unmet demand or place it on that group's hosts

### Requirement: Sizing from unmet demand within bounds and spending cap
The coordinator SHALL compute desired elastic group size from waiting jobs older than `scale_out_after_secs` that cannot fit on any eligible current host (a job exposed in a peer stealing window counts toward elastic unmet demand only after `scale_out_after_secs`), clamped by `min_hosts`, `max_hosts`, and `max_host_hours_per_day`, and SHALL shrink idle hosts only after `idle_secs` elapse.

#### Scenario: Scale out for unmet demand within cap
- **WHEN** waiting container jobs exceed `scale_out_after_secs` without fitting on current hosts and daily host-hours remain below `max_host_hours_per_day`
- **THEN** the sizing policy increases desired size up to `max_hosts`

#### Scenario: Refuse scale-out when spending cap is reached
- **WHEN** an elastic group has reached `max_host_hours_per_day`
- **THEN** the sizing policy refuses further scale-out until the daily window resets

### Requirement: Cloud provider interface with GCE backend
Elastic scaling SHALL plug in behind one provider interface (`list`, `create`, `delete`), with a Google Compute Engine Managed Instance Group implementation using `instanceGroupManagers.resize` to grow, `instanceGroupManagers.deleteInstances` only for named removable hosts, and startup `list` reconciliation after coordinator restart.

#### Scenario: Delete only named removable instances
- **WHEN** an elastic host reaches the removable state
- **THEN** the GCE backend deletes that specific instance via `instanceGroupManagers.deleteInstances` rather than shrinking the group blindly

#### Scenario: Reconcile instances after coordinator restart
- **WHEN** the coordinator restarts with an active elastic group
- **THEN** it calls provider `list` to reconcile live cloud instances against persisted group membership

### Requirement: Preemption is fenced host loss
Elastic VMs SHALL run `wrq-watchdog.container` alongside `wrq-runner.container` so cloud spot preemption is handled through fenced host loss (placement leases): lease-eligible placements declaring `rerun_on_loss = true` create a fenced successor, while unleased placements and jobs without `rerun_on_loss = true` end as `error: host lost`.

#### Scenario: Preempted host fences leased and unleased jobs
- **WHEN** an elastic host disappears due to spot preemption while running jobs
- **THEN** unleased placements and jobs without `rerun_on_loss = true` end as `error: host lost` after grace
- **AND** lease-eligible fenced placements with `rerun_on_loss = true` create a fenced successor on an eligible host
