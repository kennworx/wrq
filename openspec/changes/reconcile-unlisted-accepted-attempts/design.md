## Context

The coordinator commits an admission (host, running phase) to its store before it sends `runner-start`, and the runner records the attempt as accepted before it creates any resource. A snapshot composed from the coordinator's state can therefore predate a start that the runner has already accepted. The sweep must not take that start for an orphan.

## Decisions

**A runner-local accept sequence, not a clock.** The runner and the coordinator run on different hosts, so their clocks are not compared. Each accepted start gets the next number of a counter that never decreases and survives restarts; it is stored in the accepted record in the runner's root, not in the attempt's state directory. That is why it survives exactly the case this change handles: a missing state directory.

**Coverage is what the coordinator has read.** The `runner-retain` reply carries the runner's instance id and the highest sequence given so far, measured under the archive lock that every start also takes. The coordinator sends back the last reply it received, per host, with its next snapshot. It composes that snapshot only after the reply, so every start with a sequence up to the reply's was accepted before the reply, hence committed in the coordinator's store before the snapshot. Such a start is in the snapshot unless the coordinator has forgotten the job. A start with a higher sequence may be newer than the snapshot.

**Unknown and older means unprotected, not removed.** The runner drops the attempt from its protected set only when the coverage names its own instance id, the attempt's sequence is within the coverage, the snapshot lists it neither as live, as a kept checkpoint reference nor as retired, and it has no local state. The sweep's own rules then decide: the resource's `wrq.created` label must be older than the orphan grace, and the resource must carry this runner's instance id and host. No new label is needed.

**Everything else stays as it is.** Coverage is withheld before the first reply and after a coordinator restart, and an old coordinator sends none: the runner then protects every accepted attempt as today. A coverage that names another instance id (the runner's root was lost and its counter restarted) is ignored, so a new start with a small sequence is never mistaken for an old one. Attempts with local state keep their present rules, and a retired attempt is retired as before.

The exception narrows two texts that say an accepted attempt stays protected until explicitly retired: the main requirement "Acknowledge runner retention protection" (modified here) and "Runner orphan reconciliation" of the pending `runner-orphan-sweep` change, which is not in the main specs yet and is reconciled when it archives. The sweep protects through the live and accepted records (less the retired ones); it reads the kept checkpoint references only to leave a listed attempt in the accepted record, which is how such a reference protects resources.
