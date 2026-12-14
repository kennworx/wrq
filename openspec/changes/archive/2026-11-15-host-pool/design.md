# Design

The core pool owns one ordered queue and one ledger per host. On admission it
projects eligible waiting jobs into each host's ledger, preserving the existing
priority, FIFO, skip-ahead and lending rules. Among the earliest job's possible
admissions, choose the least loaded host. Load is the greater of the fractions of
reserved CPUs and usable memory, measured in thousandths. A container's declared
volumes prefer a host within the configured load margin. A TLA job's recorded host
restricts its future placement.

`wrq serve` remains the existing combined coordinator and local runner. A separate
pool entry point owns the global queue; `wrq runner` owns attempts and observes
local Docker independently. Runner verbs use the same Docker exec transport and
version checks. Each placement commits its reservation before issuing start.
Start retransmission observes an existing attempt rather than creating a second.
TLA starts reuse the shared expansion/supervisor and pass the selected host's
admission and size caps, using the job's current attempt identity.

Explicit resumes verify the checkpoint on the job's recorded host before changing
durable state. A saved first-in-queue flag and the host ledger's normal recovery
admission preserve #56's ordering without interrupting running jobs. Snapshot
pruning protects active attempt identities as well as explicit checkpoint
references, including retained final facts after log expiration. Those references
also retain the input tree and compressed archive needed to resume.

Archives remain on the coordinator by content hash and travel only to the chosen
runner. Runner attempt snapshots supply results and retained output. Host config
files remain the source of CPU lists, sizes and admission limits.

Container platforms are explicit data, stored on the job and attempt. An absent
list resolves to the pool's sole platform, and is rejected for a mixed pool. No
Compose, registry or image inspection infers compatibility. The declaration covers
source builds, private/local base images and all sidecars.
