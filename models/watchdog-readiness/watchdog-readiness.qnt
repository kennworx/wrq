// Local safety boundary of the independent placement watchdog. PE =
// crates/wrq-runner/src/core/placement_expiry.rs, RP = core/runner/placement.rs;
// service = crates/wrq-manager/src/runners/runner_service. Unlike placement-lease,
// no assumption that a watchdog is scheduled, ready, or alive at expiry.
//
// One rebuilding host, one watchdog at a time, one serialized runner request,
// one prepared attempt with one set of owned containers, two distinct absolute
// engine roots A/B. Time 0..3, initial deadline 1, extension 2; 3 represents a
// late check, not a real-time bound. Durable records survive process loss. Assume
// trusted private storage with working locks, swaps only between service runs,
// and a one-time operator binding never copied apart from its lease directory,
// accurate engine identity/listing and no creation after preparation. A different
// image may implement this same marker protocol. Image compatibility, engine
// aliases, clock rollback, runner cleanup, settlement grants, legacy unleased
// starts and manager retry are outside this model.
//
// Check the evidence AT each decision, not continued readiness. Publication is
// one-shot. A completed check can outlive its lock; Compose start can be delayed.
// Check deadline/engine binding, scan vs locked reread, and that only verified
// absence proves an expired stop. No eventual readiness or bounded stop claim.
module watchdog_readiness {
  type State = {
    disk: str, watchdog: str, guarded: bool, marker: bool,
    fd: str, ticket: str, phase: str, accepted: str, launchAt: int,
    now: int, root: str, deadline: int, validatedAt: int, renewing: bool, sealed: bool,
    work: str, removed: bool, evidence: str, verified: int
  }
  var s: State

  action init = s' = {
    disk: "bare", watchdog: "off", guarded: false, marker: false,
    fd: "", ticket: "", phase: "new", accepted: "", launchAt: -1,
    now: 0, root: "", deadline: 0, validatedAt: -1, renewing: false, sealed: false,
    work: "idle", removed: false, evidence: "", verified: 0
  }

  // Environment: disk rebuild and unit policy, NOT checks in PE. Require
  // the state mount and an existing state directory before mkdir -m700 -p
  // placement-expiry. The existing-directory case assumes correct permissions:
  // mkdir -p does not repair them. Bare Rust starts can bypass the unit entirely.
  action mount = all { s.disk == "bare", s' = { ...s, disk: "mounted" } }
  action restoreState = all { s.disk == "mounted", s' = { ...s, disk: "state" } }
  val canMkdir = s.disk.in(Set("state", "empty", "private", "foreign"))
  action mkdir = all {
    canMkdir, s' = if (s.disk == "state") { ...s, disk: "empty" } else s
  }
  // A valid runner-id is provisioned only on a fresh host, never by boot.
  // After a grant, only restoring the original directory brings the id back.
  val stopped = s.watchdog == "off" and s.fd == "" and s.ticket == "" and not(s.renewing)
  action bindNew = all {
    stopped, s.disk == "empty", s.phase == "new", s' = { ...s, disk: "private" }
  }
  action replaceDisk(kind: str): bool = all {
    stopped, s.phase == "running", s.disk == "private",
    s' = { ...s, disk: kind, marker: false }
  }
  action restoreOriginal = all {
    stopped, s.phase == "running", s.disk.in(Set("empty", "foreign")),
    s' = { ...s, disk: "private", marker: true }
  }
  def unitAllows(command: str): bool =
    s.disk.in(Set("empty", "private", "foreign")) and command.in(Set("pinned", "other"))

  // crates/wrq-cli/src/commands/{cli.rs:213-222,client/service.rs:32-34}:
  // watchdog / placement-expiry; wrong entrypoint or unsupported command exits.
  // PE:60-90,143-168: only continuous mode attempts locked-temp-file publication.
  // A bad engine lookup, lock/write/rename failure or missing directory leaves
  // a live scanner, not a new marker. "mixed" runs another compatible image;
  // "other" is pinned code on engine B (engine selection is NOT image pinning).
  action boot(command: str, publish: bool, guarded: bool): bool = all {
    s.watchdog == "off",
    not(guarded) or unitAllows(command),
    val continuous = command.in(Set("pinned", "mixed", "other"))
    val announced = continuous and publish and s.disk.in(Set("private", "foreign"))
    val mode = if (announced) command else if (continuous) "scan"
               else if (command == "once") "once" else "off"
    s' = { ...s, watchdog: mode, guarded: guarded, marker: s.marker or announced }
  }
  val locked = s.watchdog.in(Set("pinned", "mixed", "other"))
  val watchRoot = if (s.watchdog == "other") "B" else "A"

  // PE:73-113,143-168. Crash loses the exclusive lock and in-flight work, not
  // the file, sealed record or returned ticket. Replacement is a NEW inode.
  action stop = all {
    s.watchdog != "off",
    s' = { ...s, watchdog: "off", guarded: false, work: "idle",
           fd: if (s.fd != "" and s.ticket == "") "released" else s.fd,
           evidence: if (s.verified == 0) "" else s.evidence }
  }

  val live = s.deadline > s.now and not(s.sealed)
  // PE:92-113,447-460. For launch, check live before opening the marker.
  // One descriptor, two WouldBlock results with DockerRootDir lookup between
  // them. The fd records the first observed root; after return it is a snapshot
  // for the invariant. An empty lookup represents an error.
  action openMarker = all {
    s.fd == "" and s.ticket == "" and not(s.renewing),
    not(s.phase.in(Set("permitted", "failed"))),
    val eligible = s.phase != "granted" or live
    s' = if (eligible and s.marker and locked) { ...s, fd: watchRoot }
         else { ...s, ticket: "denied" }
  }
  action secondCheck(runnerRoot: str): bool = all {
    s.fd != "" and s.ticket == "",
    // A locked marker for another runner fails even on an identical engine.
    val same = s.disk == "private" and runnerRoot != "" and runnerRoot == watchRoot
    val held = s.fd != "released"
    s' = { ...s, ticket: if (same and held) runnerRoot else "denied" }
  }
  pure def clear(t: State): State = { ...t, fd: "", ticket: "" }
  action discard = all { s.ticket != "", s' = clear(s) }
  val ready = s.ticket.in(Set("A", "B"))
  // service/operations.rs:192-196, response.rs:278-286. The runner's image
  // reservation fence is separate from the watchdog image/version policy.
  def advertises(imageFence: bool): bool = ready and not(imageFence)
  action admit = all {
    s.phase.in(Set("new", "prepared")), advertises(false),
    s' = { ...clear(s), phase: if (s.phase == "new") "prepared" else "admitted",
           accepted: s.ticket }
  }

  // RP:69-108, PE:302-347. The launch RPC admission, grant installation and
  // final launch check each need their OWN ready_engine result. Stable sibling
  // lock serializes the grant with seal, not with watchdog exit. One initial
  // request, then renewals only. Owner abstracts host + instance matching.
  def canInstall(owner: bool, renewal: bool, deadline: int): bool =
    owner and ready and deadline > s.now and not(s.renewing) and
      (if (renewal) s.phase == "running" and live and s.root == s.ticket
       else s.phase == "admitted" and s.deadline == 0)
  action grant = all {
    canInstall(true, false, 1),
    s' = { ...clear(s), phase: "granted", accepted: s.ticket, root: s.ticket,
           deadline: 1, validatedAt: s.now }
  }
  // PE:447-471, RP:215-230. Only expiry can invalidate the saved live lease
  // during this serialized check; check time again after engine lookup.
  val launchAllowed = s.phase == "granted" and live and ready and s.ticket == s.root
  action launchCheck = all {
    s.phase == "granted", s.ticket != "",
    s' = if (launchAllowed)
           { ...clear(s), phase: "permitted", accepted: s.ticket, launchAt: s.now }
         else { ...clear(s), phase: "failed" }
  }
  // RP:220-230. Compose start cannot recreate a removed preparation. It need
  // not run in the same instant as the final check. Assume receipt still valid.
  action composeStart = all {
    s.phase == "permitted",
    s' = { ...s, phase: if (s.removed) "failed" else "running" }
  }
  val executing = s.phase == "running" and not(s.removed)

  // service/response.rs:287-315, PE:120-130,302-347. Running attempt within
  // its timeout cap. A shorter live request returns the current deadline.
  // Delay the extending rename across a tick while holding the sibling lock.
  action renew(deadline: int): bool = all {
    canInstall(true, true, deadline),
    s' = { ...clear(s), accepted: s.ticket, renewing: deadline > s.deadline,
           validatedAt: if (deadline > s.deadline) s.now else s.validatedAt }
  }
  action commitRenewal = all {
    s.renewing,
    s' = { ...s, renewing: false, deadline: 2 }
  }
  action tick = all { s.now < 3, s' = { ...s, now: s.now + 1 } }

  // PE:132-138,155-168,191-222. One path, one check in flight. Directory
  // errors and empty scans do NOT retry announce. --once drains and exits.
  val due = s.deadline != 0 and s.verified == 0 and (s.sealed or s.now >= s.deadline)
  pure def drained(t: State): State = {
    ...t, work: "idle", watchdog: if (t.watchdog == "once") "off" else t.watchdog
  }
  action scan = all {
    s.watchdog != "off", s.work == "idle",
    s' = if (s.disk == "private" and due) { ...s, work: "queued" } else drained(s)
  }
  // PE:223-270. A busy try_lock fails this pass. Reread under lock even after
  // a due scan, persist the seal, then DROP the lock before engine calls.
  action enforce = all {
    s.work == "queued",
    s' = if (not(s.renewing) and due) { ...s, sealed: true, work: "list" }
         else drained(s)
  }
  // PE:524-551. Filtered owned_ids is exact for this single attempt. A failed
  // lookup/list/command or failed proof write aborts, never supplies evidence.
  action abortCheck = all {
    s.work != "idle",
    s' = { ...drained(s), evidence: "" }
  }
  action listOwned = all {
    s.work.in(Set("list", "relist")),
    s' = if (watchRoot != s.root) drained(s)
         else if (s.removed) { ...s, work: "record", evidence: watchRoot }
         else if (s.work == "list") { ...s, work: "remove" } else drained(s)
  }
  action remove(tookEffect: bool): bool = all {
    s.work == "remove",
    s' = { ...s, removed: tookEffect, work: "relist" }
  }
  // PE:273-282. Verification time is sampled after stop, never backdated to
  // expiry. Crash before persistence leaves the sealed JSON eligible again.
  action recordAbsence = all {
    s.work == "record",
    s' = { ...drained(s), verified: s.now }
  }

  action step = any {
    mount, restoreState, mkdir, bindNew,
    replaceDisk("empty"), replaceDisk("foreign"), restoreOriginal,
    boot("invalid", false, false), boot("once", false, false),
    boot("pinned", true, false), boot("pinned", false, false),
    boot("pinned", true, true), boot("pinned", false, true),
    boot("mixed", true, false), boot("other", true, true), stop,
    openMarker, secondCheck("A"), secondCheck("B"), secondCheck(""), discard,
    admit, grant, launchCheck, composeStart, renew(1), renew(2), commitRenewal,
    tick, scan, enforce, abortCheck, listOwned, remove(true), remove(false), recordAbsence
  }

  val inv_rollout = (s.guarded implies
    (unitAllows("pinned") and s.watchdog.in(Set("pinned", "other", "scan")))) and
    (locked implies (s.marker and s.disk.in(Set("private", "foreign")))) and
    (s.work != "idle" implies s.watchdog != "off")
  // r[verify cluster.placement-readiness]
  val inv_readiness = (ready implies (s.fd == s.ticket and s.disk == "private")) and
    (s.fd.in(Set("A", "B")) and s.ticket == "" implies (locked and s.fd == watchRoot)) and
    (s.phase != "new" implies s.accepted.in(Set("A", "B")))
  // Both the initial grant and the sole extension must validate before t=1.
  // The actual rename may complete later, even after expiry.
  val inv_grant = (s.deadline != 0 implies
    (s.root.in(Set("A", "B")) and s.accepted == s.root and s.validatedAt == 0)) and
    (s.renewing implies (s.phase == "running" and s.deadline == 1 and not(s.sealed))) and
    (s.deadline == 2 implies s.phase == "running") and
    (s.phase.in(Set("running", "permitted")) implies (s.launchAt >= 0 and s.launchAt < s.deadline))
  // r[verify cluster.placement-expiry]
  val inv_expiry = (s.sealed implies (s.deadline > 0 and s.now >= s.deadline and not(s.renewing))) and
    (s.work.in(Set("list", "remove", "relist", "record")) implies s.sealed) and
    (s.work.in(Set("remove", "relist", "record")) implies watchRoot == s.root)
  val inv_stop_proof = (s.removed implies s.sealed) and
    (s.work == "record" or s.verified != 0 implies
      (s.removed and not(executing) and s.evidence == s.root)) and
    (s.verified != 0 implies (s.verified >= s.deadline and s.verified <= s.now and s.work == "idle"))
  val inv_safety = inv_rollout and inv_readiness and inv_grant and inv_expiry and inv_stop_proof

  // Directed traces share only prefixes of real transitions from init.
  run privateDisk = init.then(mount).then(restoreState).then(mkdir).then(bindNew)
  run pinned = privateDisk.then(boot("pinned", true, true))
  run admitted = pinned.then(openMarker).then(secondCheck("A")).then(admit)
    .then(openMarker).then(secondCheck("A")).then(admit)
  run granted = admitted.then(openMarker).then(secondCheck("A")).then(grant)
  run permitted = granted.then(openMarker).then(secondCheck("A")).then(launchCheck)
  run running = permitted.then(composeStart).expect(executing and s.deadline == 1 and inv_safety)
  run expired = running.then(tick).then(scan).then(enforce)
    .expect(s.sealed and executing and s.verified == 0 and inv_safety)

  run rebuildPolicyTest = init.expect(not(canMkdir) and not(unitAllows("pinned")))
    .then(mount).expect(not(canMkdir) and not(unitAllows("pinned")))
    .then(restoreState).expect(canMkdir and not(unitAllows("pinned")))
    .then(mkdir).then(mkdir).expect(unitAllows("pinned") and not(unitAllows("mixed")))
    .then(bindNew).then(boot("pinned", true, true)).then(openMarker).then(secondCheck("A"))
    .expect(s.guarded and advertises(false) and not(advertises(true)) and inv_safety)

  run emptyReplacementTest = running.then(stop).then(replaceDisk("empty")).then(mkdir)
    .then(boot("pinned", true, true)).then(tick).then(scan).then(openMarker)
    .expect(executing and due and not(locked) and not(ready) and s.work == "idle" and inv_safety)
    .then(discard).then(stop).then(restoreOriginal).then(boot("pinned", true, true))
    .then(scan).then(enforce).then(listOwned).then(remove(true)).then(listOwned)
    .then(recordAbsence).expect(s.verified == 1 and not(executing) and inv_safety)

  run foreignReplacementTest = running.then(stop).then(replaceDisk("foreign"))
    .then(boot("pinned", true, true)).then(openMarker).then(secondCheck("A"))
    .expect(locked and not(advertises(false)) and not(canInstall(true, true, 2)) and inv_safety)
    .then(discard).then(stop).then(restoreOriginal).then(boot("pinned", true, true))
    .then(openMarker).then(secondCheck("A")).expect(canInstall(true, true, 2) and inv_safety)

  run missingDirectoryNeedsRestartTest = init.then(mount).then(restoreState)
    .then(boot("pinned", true, false)).then(scan).then(scan)
    .expect(s.watchdog == "scan" and not(s.marker))
    .then(mkdir).then(scan).then(scan).then(openMarker)
    .expect(s.watchdog == "scan" and s.ticket == "denied" and not(advertises(false)))
    .then(discard).then(stop).then(bindNew).then(boot("pinned", true, true))
    .then(openMarker).then(secondCheck("A")).expect(advertises(false) and inv_safety)

  run commandAndOnceTest = privateDisk.then(boot("invalid", false, false)).then(openMarker)
    .expect(s.watchdog == "off" and s.ticket == "denied" and not(unitAllows("invalid")))
    .then(discard).then(boot("once", false, false)).then(openMarker).then(scan)
    .expect(s.watchdog == "off" and not(s.marker) and not(ready) and inv_safety)

  run mixedImageCanLaunchTest = privateDisk.then(boot("mixed", true, false))
    .then(openMarker).then(secondCheck("A")).expect(not(unitAllows("mixed")) and advertises(false))
    .then(admit).then(openMarker).then(secondCheck("A")).then(admit)
    .then(openMarker).then(secondCheck("A")).then(grant)
    .then(openMarker).then(secondCheck("A")).then(launchCheck).then(composeStart)
    .expect(s.watchdog == "mixed" and executing and inv_safety)

  run engineIdentityTest = pinned.then(openMarker).then(secondCheck(""))
    .expect(s.ticket == "denied" and not(advertises(false))).then(discard)
    .then(openMarker).then(secondCheck("B")).expect(locked and not(ready) and inv_safety)

  run replacedInodeTest = admitted.then(openMarker).then(stop).then(boot("pinned", true, true))
    .expect(locked and s.fd == "released").then(secondCheck("A"))
    .expect(s.ticket == "denied" and not(canInstall(true, false, 1)) and s.deadline == 0 and inv_safety)

  run staleMarkerBlocksLaunchTest = granted.then(stop).then(openMarker)
    .expect(s.marker and s.ticket == "denied" and not(launchAllowed))
    .then(launchCheck).expect(s.phase == "failed" and not(executing) and inv_safety)

  run lostAfterGrantProbeTest = admitted.then(openMarker).then(secondCheck("A")).then(stop)
    .expect(not(locked) and canInstall(true, false, 1)).then(grant)
    .then(openMarker).then(launchCheck)
    .expect(s.deadline == 1 and s.phase == "failed" and inv_safety)

  run expiredDuringLaunchCheckTest = granted.then(openMarker).then(tick).then(secondCheck("A"))
    .expect(ready and not(launchAllowed)).then(launchCheck)
    .expect(s.phase == "failed" and not(executing) and inv_safety)

  run lostAfterLaunchProbeTest = granted.then(openMarker).then(secondCheck("A")).then(stop)
    .then(launchCheck).then(composeStart).then(tick).then(tick).then(tick)
    .expect(executing and due and not(locked) and not(s.sealed) and s.verified == 0 and inv_safety)
    .then(boot("pinned", true, true)).then(scan).then(enforce).then(listOwned)
    .then(remove(true)).then(listOwned).then(recordAbsence)
    .expect(not(executing) and s.verified == 3 and inv_safety)

  run launchEngineChangedTest = granted.then(stop).then(boot("other", true, true))
    .then(openMarker).then(secondCheck("B")).expect(ready and not(launchAllowed))
    .then(launchCheck).expect(s.phase == "failed" and s.root == "A" and inv_safety)

  run leaseEngineChangedTest = running.then(stop).then(boot("other", true, true))
    .then(openMarker).then(secondCheck("B")).expect(ready and not(canInstall(true, true, 2)))
    .then(discard).then(tick).then(scan).then(enforce).then(listOwned)
    .expect(s.sealed and s.work == "idle" and s.verified == 0 and executing and inv_safety)

  run renewalGuardsTest = admitted.then(openMarker).then(secondCheck("A"))
    .expect(not(canInstall(true, true, 2)) and not(canInstall(false, false, 1)))
    .then(grant).then(openMarker).then(secondCheck("A")).then(launchCheck).then(composeStart)
    .then(stop).then(openMarker).expect(not(canInstall(true, true, 2))).then(discard)
    .then(boot("pinned", true, true)).then(openMarker).then(secondCheck("A"))
    .expect(not(canInstall(false, true, 2))).then(renew(2)).then(commitRenewal)
    .then(openMarker).then(secondCheck("A")).then(renew(1))
    .expect(s.deadline == 2 and not(s.renewing)).then(tick).then(scan)
    .expect(not(due) and not(s.sealed)).then(tick).then(scan).then(enforce)
    .then(openMarker).then(secondCheck("A"))
    .expect(s.sealed and not(canInstall(true, true, 3)) and inv_safety)

  run expiredBeforeRenewalTest = running.then(openMarker).then(secondCheck("A")).then(tick)
    .expect(ready and not(s.sealed) and not(canInstall(true, true, 2)) and inv_safety)

  run lostAfterRenewalProbeTest = running.then(openMarker).then(secondCheck("A")).then(stop)
    .then(renew(2)).then(commitRenewal).then(tick)
    .expect(not(locked) and s.deadline == 2 and live and executing and inv_safety)

  run scanRereadsRenewedLeaseTest = running.then(openMarker).then(secondCheck("A"))
    .then(renew(2)).then(tick).then(scan).then(enforce)
    .expect(s.renewing and s.work == "idle" and not(s.sealed))
    .then(scan).expect(s.work == "queued" and due).then(commitRenewal).then(enforce)
    .expect(s.deadline == 2 and not(s.sealed) and s.work == "idle" and executing and inv_safety)

  run scannerWithoutReadinessTest = running.then(stop).then(boot("pinned", false, true))
    .then(openMarker).expect(s.watchdog == "scan" and s.marker and not(ready))
    .then(discard).then(tick).then(scan).then(enforce).then(listOwned).then(remove(true))
    .then(listOwned).then(recordAbsence).expect(s.verified == 1 and not(locked) and inv_safety)

  run failedRemovalAndProofRetryTest = expired.then(listOwned).then(remove(false)).then(listOwned)
    .expect(s.sealed and executing and s.work == "idle" and s.verified == 0)
    .then(scan).then(enforce).then(listOwned).then(remove(true)).then(abortCheck)
    .expect(s.removed and s.verified == 0 and due)
    .then(scan).then(enforce).then(listOwned).then(stop)
    .expect(s.verified == 0 and s.evidence == "" and due)
    .then(boot("once", false, false)).then(scan).then(enforce).then(listOwned).then(recordAbsence)
    .expect(s.verified == 1 and not(due) and s.watchdog == "off" and inv_safety)

  run delayedStartBeforeRemovalTest = permitted.then(tick).then(scan).then(enforce)
    .then(composeStart).expect(s.sealed and executing and s.verified == 0 and inv_safety)
    .then(listOwned).then(remove(true)).then(listOwned).then(recordAbsence)
    .expect(s.verified == 1 and not(executing) and inv_safety)

  run delayedStartAfterProofTest = permitted.then(tick).then(scan).then(enforce)
    .then(listOwned).then(remove(true)).then(listOwned).then(recordAbsence).then(composeStart)
    .expect(s.phase == "failed" and not(executing) and s.verified == 1 and inv_safety)
}
