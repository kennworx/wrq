# Restricted job form and sandbox for peer jobs

Design only. The first
version of this form is for **trusted friends only**. The owner's rules in
 put authenticated peer
traffic between coordinators (mgrs), leave the local runner channel unauthenticated,
and give local jobs priority. The first trusted-peer exchange in
 does not require this form.
This page specifies the later restricted path; it does not change local jobs,
Forgejo CI, or the first peer exchange.

## Which path handles an offer

The receiving operator chooses when to switch its mgr to restricted intake.
After that cutover, **every peer offer to that mgr** must use the restricted
path, regardless of protocol version or any sender-supplied job field. The
ordinary peer path is retired at that receiver, not kept as an exception for
the same friend. Drain existing ordinary peer attempts before cutover. For
any ordinary job still queued, tell the origin to submit a fresh offer; do
not start it under the old policy. Refuse any offer that
cannot satisfy the restricted form or cannot run on an eligible sandbox host;
never send it to the ordinary path. Local submissions are not part of this
cutover.

## What a guest may offer

Start with one offline **container job**, one Compose service named `job`, and
no sidecars. The job file supplies the job quota; the Compose file describes
only the service and its scratch. These are allowlists, not examples of fields
that can be added to an otherwise ordinary Compose project.

| Part | Allowed |
| --- | --- |
| Image (`services.job.image`) | A fully qualified image pinned by digest, approved and preloaded by the receiving operator for the selected platform. Verify the local image identity against that approval before create. No build, tag-only image, or pull on the job's behalf. The operator checks that the image can run as the required non-root user and declares no implicit image volumes or health check. |
| Command (`services.job.command`) | A nonempty list of literal argument strings beginning with an absolute executable path in the image. Use that list as the process arguments, replacing the image entrypoint and default command. The mgr and runner do not interpret it with a host shell. This is not a filter on what code executes inside the container. |
| Environment (`services.job.environment`) | Optional map of valid variable names to literal strings for the container only. No unset values, host inheritance, interpolation, environment files, or secrets. It is not wrq's Compose interpolation environment. Approved images must not embed secrets either. |
| Volumes (`services.job.volumes`, top-level `volumes`) | Optional long-form mounts with `type: volume`, `source` and `target` only. Each source is a distinct empty top-level volume declaration (`{}`); each is mounted once at a distinct path directly under `/scratch/`. Names and path components use only letters, digits, `_` and `-`. These names are declarations of scratch, not names of engine volumes. The runner provides fresh, empty size-capped tmpfs at those targets, owned by the job user. Nothing persists or is shared between attempts. |
| Job quota (`cpus`, `memory`, `timeout` in the job file) | All three required, positive and bounded by the applicable peer and host maxima. Refuse oversized requests rather than changing the offer silently. Count the full declaration at admission. The ledger must also respect the peer's aggregate capacity limits and local-job priority. |

No other job-file execution options are carried over. In particular, there is
no source/build context, uploaded job tree, host or device mount, persistent
or external volume, volume driver, tools volume, runtime socket, privileged
service, capability request, namespace selection, or network declaration.
No port publishes, configs, secrets, or forge credentials. Prepare offline
inputs and dependencies in the approved image. The origin gets bounded logs
and an outcome, not a copy of the scratch volumes.

## What the receiving mgr checks

1. **Identify the peer and apply the accept policy.** Use the authenticated
   mgr-to-mgr key, not the job owner label or a Compose label. The peer must be
   a configured friend, and the offer must match the configured project, job,
   kind and capacity rules (,
). An accepted name is
   not a substitute for checking the shape. Keep the unauthenticated local
   runner and client interfaces off networks reachable by peers or jobs;
   only the local mgr and trusted local operators may reach runner control.
2. **Parse the offered Compose bytes as data, not a Compose project.** Bound
   document size, nesting, and the number and length of fields. Decode one YAML
   document into the allowlisted shape above. Refuse duplicate keys, anchors,
   aliases, merges, explicit tags, and unknown fields at every level. Refuse
   interpolation syntax, `include`, `extends`, profiles and references that
   would make the mgr or runner read another file.
   Do not run `compose config` on the offer: resolving a file or expanding
   environment values is already more access than a peer should have.
3. **Check values and the selected host.** Validate types, quota ranges,
   image approval and platform, and the correspondence between declared
   volumes and mount targets. Place only on an opted-in host that can enforce
   the complete sandbox. If none qualifies, refuse; do not fall back to the
   ordinary container job path. A conforming job that only lacks spare capacity
   has a placement wait, not a shape refusal.
4. **Send only the checked values.** Bind the image digest, literal arguments
   and environment, scratch declarations and quota to the accepted attempt.
   The runner constructs the container from those values and local policy;
   it never reads the offered Compose file or layers an override on it.
   A changed offer requires a fresh check. Before starting a queued job,
   recheck current peer policy and host eligibility. Before starting the
   process, verify the effective runtime configuration, including all mount
   sources and targets, against the sandbox policy below. Check the final
   runtime configuration, not merely the Compose fields or requested mounts:
   if the runner cannot account for automatic or late-added mounts, refuse
   to start and remove the created container. Recovery must reuse the checked
   values and deadlines, not reinterpret the peer's submission.

Give the origin a reason with the field and the rule (or a location for a
parse error), for example `services.job.privileged: field not allowed for a
peer job`, `services.job.volumes[0].source: not declared`, or
`timeout: exceeds this host's peer job cap of 10m` (an example cap, not a
default). Refuse invalid offers before any container, volume or network is
created for the job. If the runtime fails verification after create, report
the host requirement that could not be met and clean up without starting it.
Do not return argument or environment values, raw Compose output, or host
paths in refusals.

## What the runner enforces

- Run as a fixed non-root UID and GID inside a private user namespace on a
  rootless engine, with no supplemental groups or Linux capabilities and with
  `no-new-privileges`. Keep the approved seccomp and host security profiles
  enabled. Use private process and IPC namespaces, a read-only root filesystem,
  and bounded, non-executable scratch mounts. The image must work without
  writes outside the supplied scratch or the runtime's bounded private tmpfs.
- Disable automatic host-content injection in the effective Podman config for
  the dedicated account, including all applicable
  [`mounts.conf`](https://github.com/containers/common/blob/main/docs/containers-mounts.conf.5.md)
  defaults.
  Apart from the approved image, declared scratch and private tmpfs, allow
  only the runtime's private `/proc`, restricted `/sys` and minimal `/dev`
  (basic pseudo-devices, no host devices), and job-local `/etc/hosts`,
  `/etc/hostname` and `/etc/resolv.conf` if needed. Generate those files from
  sandbox values, with no host aliases or DNS servers; do not copy or mount
  the host's versions. No other host files, sockets, or credentials may enter,
  even read-only. An engine whose effective mounts cannot be verified before
  the job process starts is not eligible.
- Use **no network** for this version: private network namespace with loopback
  only (`network_mode: none`), no shared network, ingress or egress, including
  DNS. The mgr transfers the offer and retrieves logs; the process itself
  does not need the RPC endpoint or the forge. Neither a named egress list nor
  forge-only access is a fallback. If either is needed later, make it a separate
  operator policy enforced outside the container and review which destinations
  and credentials it exposes before allowing those jobs.
- Put the container and its children under hard CPU and memory limits (not
  CPU shares alone), bound process count, disable swap for the job and bound
  scratch and logs. Verify the selected engine actually applies the limits.
  The runner enforces the wall-clock time cap from launch, and the
  placement lease can stop the
  attempt sooner. The host must enforce the deadlines even if the mgr or
  runner service is unreachable; recovery never resets them.
  Terminate the whole attempt by the earlier deadline, then remove its
  container and scratch. Keep its reservation while cleanup is uncertain.

## Local priority after admission

For the first restricted version, if an otherwise admissible local job needs
CPUs or memory held by a guest, stop the guest and clean up rather than wait
for its deadline. End it as cancelled with a reason naming the local capacity
need; do not retry it automatically. Release both reservations only after
confirmed cleanup, then admit the local job ahead of any guest. This is not a
freeze: a freeze can yield CPUs where the ledger supports that, but it keeps
the memory reservation. Defer freeze and thaw for CPU-only contention on this
restricted path; 's earlier ordinary path is unchanged.

## What the host operator still owns

**First restricted version: rootless Podman under a dedicated local account
on an opted-in host.** Give that account separate engine storage and no access
to production engine sockets, unrelated private source, or other credentials. The
operator owns the patches, namespaces, security profiles, cgroup delegation,
log and storage limits, network separation of the control interfaces, and
expiry enforcement. Prove on the target host that the runtime applies the
isolation and limits, that expiry works without the runner service, and that
cleanup leaves nothing for a later attempt. Leave guest placement disabled on
hosts where those requirements are not met.

Rootless Podman reduces the privileges of the engine but still shares a kernel;
it does not protect the job from the host operator. Do not rely on wrq labels,
the [tools namespace](tools-volume-isolation.md), or the filtering Docker socket
for isolation. For a host with sensitive local work, prefer a
separate disposable VM with no sensitive mounts or network access, running
rootless Podman inside it. Before considering strangers, revisit the threat
model: evaluate a dedicated VM or an isolated runtime such as gVisor
(user-space kernel) or Kata (lightweight VM), including compatibility with
wrq's limits, deadlines, and cleanup. None of those options hides job inputs
from the operator who controls the machine.

## Questions for the owner

| Question | Recommendation |
| --- | --- |
| Friends or strangers? | **Friends only** in the first version, as the owner decided on 2026-12-05. Admit only explicitly named mgr keys; revisiting the trust boundary for strangers requires a separate decision. |
| Which jobs? | Start with named projects and named single-service offline test jobs using approved images. Keep jobs requiring builds on the receiving host, shared state, network access, TLA, Quint, or native forge workflows local for now. Expand only for a specific workload that can be bounded. |
| Must source stay confidential from the receiving operator? | Assume the operator can read image layers, job inputs, environment and logs. Offer only work the origin is authorized to disclose to that operator; do not send credentials or require source confidentiality in the first version. If the operator must not see the source, keep the job local. |
