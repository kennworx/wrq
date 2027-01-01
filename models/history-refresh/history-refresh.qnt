// Completed history in a pool. A confirmed miss suppresses ordinary full
// fetches, not retain probes. It neither expires logs nor settles a hold.
// A matching live stamp must identify the saved payload. Check probes at
// their reads, not at delivery. Outcome and checkpoint belong to the Job.
//
// One host, one current attempt, one $host and one ~job task. Initially cold;
// one write or runner replacement, two possible instances, generations 1/2/4,
// counts 1/2. Row loss (including an absent DB), restoration of the same
// snapshot, errors and restarts can recur. Payload is a ghost identity, not
// part of the wire comparison. Assume no reuse of a stamp for different data,
// permanent published expiry and no other cache writers. A load hold has a known
// owner. Abstract log bytes, marker contents, placement, persistence of hold
// releases, batch rotation and time. No claim of eventual or instant freshness.
// Paths below: pool_service[/...] in wrq-manager/src/cluster, operations.rs in
// wrq-manager/src/runners/runner_service, storage/ and core/runner in wrq-runner/src.
module history_refresh {
  // Only present stamps use generation and count. Deliberately leave those
  // fields equal to the initial snapshot so numbers cannot encode absence.
  type Stamp = { status: str, instance: int, generation: int, count: int }
  pure val first: Stamp = { status: "present", instance: 1, generation: 1, count: 1 }
  pure val cold: Stamp = { ...first, status: "cold" }
  pure def missing(instance: int): Stamp = { ...first, status: "missing", instance: instance }
  type Source = { stamp: Stamp, data: int, row: bool, marker: bool }
  pure val original: Source = { stamp: first, data: 1, row: true, marker: false }

  type Probe = { stage: str, offered: Stamp, observed: Stamp }
  pure val idleProbe: Probe = { stage: "idle", offered: cold, observed: cold }
  type Fetch = { stage: str, viaHold: bool, owner: int, version: Stamp, data: int, expired: bool }
  pure val idleFetch: Fetch = { stage: "idle", viaHold: false, owner: 0,
    version: cold, data: 0, expired: false }
  type State = {
    kind: str, working: bool, held: bool, cancelled: bool, outcome: str, checkpoint: bool,
    source: Source, local: int, marker: bool, known: Stamp, probe: Probe, fetch: Fetch,
  }
  var s: State

  // Host-lost Jobs may have no local row. A held Job's runner can report
  // different facts from the Job's final outcome (settlement.rs:379-406).
  pure val loadCases = Set("heldEnded", "heldPaused", "heldRunning", "heldUnclean")
  pure val excluded = Set("active", "noAttempt", "cpuHold", "lostLease")
  pure def history(kind: str, cancelled: bool): str =
    if (cancelled) "cancelled"
    else if (kind == "paused") "paused"
    else if (loadCases.contains(kind) or kind == "cpuHold" or kind == "lostLease") "hostLost"
    else if (kind == "active") "running" else "ended"
  pure def initial(kind: str): State = {
    kind: kind, working: true, held: loadCases.contains(kind) or kind == "cpuHold" or kind == "lostLease",
    cancelled: false, outcome: history(kind, false), checkpoint: kind == "paused",
    source: original, local: if (loadCases.contains(kind) or kind == "empty") -1 else 0,
    marker: false, known: cold, probe: idleProbe, fetch: idleFetch,
  }
  action init = {
    nondet kind = Set("paused", "ended", "lease", "empty").union(loadCases).union(excluded).oneOf()
    s' = initial(kind)
  }

  // storage/attempt_db.rs:212-236,707-725: facts and optional logs commit
  // together. Even a same-ms save of facts with the same log count advances.
  action save(now: int): bool = all {
    s.source == original,
    s' = { ...s, source: { ...s.source, data: 2, stamp: { ...s.source.stamp,
      generation: if (now > s.source.stamp.generation) now else s.source.stamp.generation + 1 } } },
  }
  // storage/attempt_db.rs:313-325,448-470: exercise the independent save_logs
  // interface, not a claim that the service appends to every ended stream.
  action appendLog = all {
    s.source == original,
    s' = { ...s, source: { ...s.source, data: 2, stamp: { ...s.source.stamp, count: 2 } } },
  }
  // core/runner.rs:366-369: a different state directory, NOT just a restart.
  // One RPC executes on one instance; its reply can be delayed across replacement.
  action replaceRunner = all {
    s.source.data == 1, not(s.source.marker),
    not(Set("sampled", "read").contains(s.fetch.stage)), s.probe.stage != "compared",
    s' = { ...s, source: { ...s.source, data: 2, stamp: { ...s.source.stamp, instance: 2 } } },
  }
  // storage/retention.rs:267-284; core/runner/store.rs:56-61. The environment
  // supplies confirmed expiry. Row loss without publication is a separate fault.
  action expire = all {
    s.source.data == 1, not(s.source.marker),
    not(s.held) or s.kind == "heldPaused" or s.kind == "heldEnded",
    s' = { ...s, source: { ...s.source, marker: true } },
  }
  action loseRow = all {
    s.source == original or (s.source.marker and s.source.row),
    s' = { ...s, source: { ...s.source, row: false } },
  }

  action restore = all {
    not(s.source.row), not(s.source.marker),
    s' = { ...s, source: { ...s.source, row: true } },
  }
  val current = if (s.source.row) s.source.stamp else missing(s.source.stamp.instance)

  // pool_service.rs:551-580; retention.rs:13-65,84-106. The loop cannot
  // interleave another manager operation within refresh_snapshot. Sending an
  // empty $ request has no cache effect and is projected out.
  val free = not(Set("saved", "published").contains(s.fetch.stage))
  val inLedger = s.working and s.kind != "active"
  val target = inLedger and s.kind != "lostLease" and s.kind != "noAttempt"
    and s.kind != "cpuHold" and (s.held or (s.known == cold and s.local >= 0))
  action refresh = all {
    free,
    s' = { ...s, known: if (inLedger) s.known else cold,
      probe: if (inLedger and s.known != cold and s.probe == idleProbe)
        { ...idleProbe, stage: "sent", offered: s.known } else s.probe,
      fetch: if (target and s.fetch == idleFetch)
        { ...idleFetch, stage: "sent", viaHold: s.held } else s.fetch },
  }

  // operations.rs:489-510; storage/attempt_db.rs:545-567. On the same
  // runner sample the optional row first. Even with no DB, a matching
  // observation still needs a marker check. IO errors fail the RPC.
  action checkRow = all {
    s.probe.stage == "sent",
    s' = { ...s, probe: if (s.probe.offered.instance != s.source.stamp.instance)
      { ...s.probe, stage: "changed" }
      else { ...s.probe, stage: "compared", observed: current } },
  }
  action checkMarker = all {
    s.probe.stage == "compared",
    {
      val seen = s.probe.observed
      val matches = s.probe.offered.status == seen.status and (seen.status == "missing" or
        (s.probe.offered.generation == seen.generation and s.probe.offered.count == seen.count))
      s' = { ...s, probe: { ...s.probe,
        observed: if (matches and s.source.marker) cold else seen,
        stage: if (matches and not(s.source.marker)) "same" else "changed" } }
    },
  }
  // observation.rs:46-63 removes by id, not a compare-and-swap. A late
  // changed reply can discard newer trust, but cannot install any version.
  action deliverProbe = all {
    free, Set("same", "changed").contains(s.probe.stage),
    s' = { ...s, probe: idleProbe, known: if (s.probe.stage == "changed") cold else s.known },
  }
  action failProbe = all {
    free, s.probe != idleProbe, s' = { ...s, probe: idleProbe },
  }

  // operations.rs:51-92,410-413; storage/attempt_db.rs:534-542. Ordinary
  // retention samples before recovery and propagates errors. A load hold
  // uses ordinary observation instead, where the version is best effort.
  action sample(readable: bool): bool = all {
    s.fetch.stage == "sent",
    s' = { ...s, fetch: if (not(readable) and not(s.fetch.viaHold)) idleFetch else
      { ...s.fetch, stage: "sampled", owner: s.source.stamp.instance,
        version: if (readable and (s.source.row or not(s.fetch.viaHold))) current else cold } },
  }
  // operations.rs:65-92; core/runner/store.rs:151-170. Only a sampled
  // absence with no expiry marker can short-circuit retention recovery.
  // Losing the row AFTER a positive sample instead fails recovery.
  action recover = all {
    s.fetch.stage == "sampled",
    s' = { ...s, fetch:
      if (s.fetch.version.status == "missing" and not(s.source.marker))
        { ...s.fetch, stage: "miss" }
      else if (s.source.marker or s.source.row)
        { ...s.fetch, stage: "read", data: s.source.data, expired: s.source.marker }
      else idleFetch },
  }
  // observation.rs:286-311. Bind the reply to the current host, attempt
  // and responding instance. Recheck eligibility; never write a row or log.
  action deliverMiss(identityOk: bool): bool = all {
    s.fetch.stage == "miss",
    s' = { ...s, fetch: idleFetch,
      known: if (identityOk and target and not(s.held)) s.fetch.version else s.known },
  }
  // operations.rs:92-102,445-450: recheck expiry. Neither path caches
  // logs from an expired reply.
  action reply = all {
    s.fetch.stage == "read",
    s' = { ...s, fetch: { ...s.fetch, stage: "reply", expired: s.source.marker } },
  }
  // settlement.rs:134-138,379-406,427-442: generic failure cannot settle
  // the hold. A fresh, safe refusal bound to the exact host and owner can.
  action failFetch = all {
    free, s.fetch != idleFetch, s' = { ...s, fetch: idleFetch },
  }
  action absenceProof(owner: int): bool = all {
    s.fetch.stage == "sent", s.held, not(s.source.row), not(s.source.marker),
    s' = { ...s, held: owner != 1, fetch: idleFetch },
  }

  // A generation-changing update can finish the initial held attempt.
  val finished = loadCases.contains(s.kind) and s.fetch.data == 2 and s.source.stamp.generation > 1
  val ended = finished or not(Set("heldRunning", "heldPaused", "paused").contains(s.kind))
  val cleaned = finished or not(Set("heldRunning", "heldUnclean").contains(s.kind))
  val settled = cleaned and (ended or s.kind == "paused" or s.kind == "heldPaused")
  // settlement.rs:134-138,215-218; observation.rs:315-347. Malformed or
  // mismatched attempts are rejected. Only settled placement history binds
  // the cache write itself to the original instance. Hold proof is stricter
  // than the ordinary cache write, and is processed even if the write fails.
  action settle(identityOk: bool, writeOk: bool): bool = all {
    s.fetch.stage == "reply",
    {
      val valid = identityOk and (s.kind != "lease" or (settled and s.fetch.owner == 1))
      val release = identityOk and s.fetch.owner == 1 and ended and cleaned
      val commit = valid and writeOk
      s' = { ...s, held: s.held and not(release),
        local: if (commit and not(s.fetch.expired)) s.fetch.data else s.local,
        marker: s.marker or (commit and s.fetch.expired),
        fetch: if (commit) { ...s.fetch, stage: if (s.fetch.expired) "published" else "saved" }
               else idleFetch }
    },
  }
  // observation.rs:334-358. A crash here loses the volatile stamp but not
  // the successful save or marker. A failed deletion can leave the row.
  action remember = all {
    s.fetch.stage == "saved",
    s' = { ...s, fetch: idleFetch,
      known: if (s.fetch.version.status == "present" and settled) s.fetch.version else s.known },
  }
  action removeExpired(ok: bool): bool = all {
    s.fetch.stage == "published",
    s' = { ...s, local: if (ok) -1 else s.local, fetch: idleFetch },
  }

  // wrq-manager/src/core/manager.rs:369; core/manager/retention.rs:9-26.
  // Eviction leaves a durable Job for job_by_id; prune is at the next refresh.
  action restart = s' = { ...s, known: cold, probe: idleProbe, fetch: idleFetch }
  action evict = all {
    free, s.working, not(s.held), s.outcome == "ended" or s.outcome == "cancelled",
    s' = { ...s, working: false },
  }
  // cluster/tests/pool_service_tests/retention.rs:77-141: a paused Job can
  // be cancelled while the RPC still describes the prior attempt.
  action cancel = all {
    free, s.outcome == "paused",
    s' = { ...s, cancelled: true, outcome: "cancelled", checkpoint: false },
  }

  action step = any {
    save(1), save(4), appendLog, replaceRunner, expire, loseRow, restore,
    refresh, checkMarker, checkRow, deliverProbe, failProbe,
    sample(true), sample(false), recover, deliverMiss(true), deliverMiss(false),
    reply, failFetch, absenceProof(1), absenceProof(2),
    settle(false, true), settle(true, false), settle(true, true), remember,
    removeExpired(true), removeExpired(false), restart, evict, cancel,
  }

  // Detect aliasing even if the actual saved data changes but a stamp does not.
  val inv_generation = (s.source.data == 2 and s.source.stamp.instance == 1
    and s.source.stamp.count == 1) implies s.source.stamp.generation > first.generation
  val inv_probe = Set("same", "changed").contains(s.probe.stage) implies
    ((s.probe.stage == "same") == (s.probe.offered == s.probe.observed))
  val inv_snapshot = and {
    (s.fetch.stage == "saved") implies (s.local == s.fetch.data and not(s.fetch.expired)),
    (s.fetch.stage == "published") implies (s.marker and s.fetch.expired),
    // An expired answer installs nothing. An old hint from a held fetch
    // can still await $ invalidation: it does not prevent the next ~ task.
    s.marker implies s.source.marker,
    (s.marker and s.known != cold) implies (s.held and target),
    (s.known.status == "present" and not(s.marker)) implies
      (s.local == 2 or (s.local == 1 and s.known == first
        and not(Set("heldRunning", "heldUnclean").contains(s.kind)))),
    (s.source.row and not(s.source.marker) and s.source.stamp == s.known) implies
      (s.local == s.source.data),
    (s.local == -1) implies (s.marker or s.kind == "empty" or loadCases.contains(s.kind)),
    (s.kind == "lease" and s.known.status == "present") implies (s.known.instance == 1),
    (s.fetch.stage == "miss") implies (not(s.fetch.viaHold) and s.fetch.version == missing(s.fetch.owner)),
    (s.known.status == "missing") implies
      (s.local >= 0 and not(s.marker) and not(s.held) and not(target) and s.fetch == idleFetch),
  }
  val inv_dispatch = and {
    (s.known != cold and s.fetch != idleFetch) implies s.fetch.viaHold,
    (s.known != cold and not(s.held)) implies not(target),
    excluded.contains(s.kind) implies (not(target) and s.fetch == idleFetch and s.known == cold),
    (not(s.working) or (s.local == -1 and not(s.held))) implies not(target),
    (s.working and s.held and loadCases.contains(s.kind)) implies target,
  }
  // r[verify storage.retention-refresh]
  val inv_history = s.outcome == history(s.kind, s.cancelled)
    and s.checkpoint == (s.kind == "paused" and not(s.cancelled))
  val inv_safety = inv_generation and inv_probe and inv_snapshot and inv_dispatch and inv_history

  // Directed traces use only steps above. Check the intermediate observations
  // as well as the final result, including where a deliberately stale hit is OK.
  action start(kind: str): bool = s' = initial(kind)
  action check(ok: bool): bool = all { assert(ok and inv_safety), s' = s }
  action readHistory = refresh.then(sample(true)).then(recover)
  action miss = readHistory.then(deliverMiss(true))
  action answer = readHistory.then(reply)
  action install = settle(true, true).then(remember)
  action warm = answer.then(install)
  action compare = checkRow.then(checkMarker)
  action probe = refresh.then(compare).then(deliverProbe)
  action invalidate = probe.then(check(s.known == cold and s.local == 1 and target))
  action instanceChanged = refresh.then(checkRow).then(check(s.probe.stage == "changed"))
    .then(deliverProbe).then(check(s.known == cold and target))

  run coldWarmRestartTest = start("ended").then(answer).then(settle(true, true))
    .then(check(s.local == 1 and s.known == cold))
    .then(restart).then(check(target and s.local == 1)).then(warm)
    .then(check(s.known == first and not(target)))
    .then(probe).then(probe).then(check(s.fetch == idleFetch and s.local == 1 and s.known == first))
    .then(restart).then(check(s.known == cold and s.local == 1 and target))

  run sameMillisecondTest = start("ended").then(warm).then(save(1))
    .then(check(s.source.stamp.generation == 2 and s.source.stamp.count == first.count))
    .then(invalidate).then(warm).then(check(s.local == 2 and s.known == s.source.stamp and not(target)))

  run logCountTest = start("ended").then(warm).then(appendLog)
    .then(check(s.source.stamp == { ...first, count: 2 })).then(invalidate)
    .then(warm).then(check(s.local == 2 and s.known.count == 2))

  run instanceChangeTest = start("ended").then(warm).then(replaceRunner)
    .then(instanceChanged).then(warm)
    .then(check(s.local == 2 and s.known == { ...first, instance: 2 }))

  run settledLeaseTest = start("lease").then(warm).then(loseRow).then(invalidate).then(miss)
    .then(replaceRunner).then(instanceChanged).then(miss)
    .then(check(s.known == missing(2) and s.local == 1 and not(target)))
    .then(restore).then(invalidate).then(answer).then(settle(true, true))
    .then(check(s.local == 1 and s.fetch == idleFetch and s.known == cold and target))

  run recoveryRaceTest = start("ended").then(refresh).then(sample(true)).then(save(4))
    .then(recover).then(reply).then(install)
    .then(check(s.local == 2 and s.known == first and s.source.stamp.generation == 4))
    .then(probe).then(check(target)).then(warm).then(check(s.known == s.source.stamp))

  run postReadRaceTest = start("ended").then(refresh).then(sample(true)).then(recover)
    .then(save(1)).then(reply).then(install)
    .then(check(s.local == 1 and s.known == first and s.source.data == 2))
    .then(invalidate).then(warm).then(check(s.local == 2 and not(target)))

  run probeRaceTest = start("ended").then(warm).then(refresh).then(compare)
    .then(appendLog).then(deliverProbe).then(check(s.known == first and s.local == 1 and not(target)))
    .then(refresh).then(compare).then(failProbe)
    .then(check(s.known == first and s.local == 1)).then(invalidate)

  run markerRaceTest = start("ended").then(warm).then(refresh).then(compare)
    .then(expire).then(deliverProbe)
    .then(check(s.known == first and not(target) and s.source.marker and s.source.row))
    .then(invalidate).then(answer)
    .then(check(s.fetch.expired and s.fetch.version == first)).then(settle(true, false))
    .then(check(not(s.marker) and s.local == 1 and target))
    .then(answer).then(settle(true, true)).then(removeExpired(false))
    .then(check(s.marker and s.local == 1 and target)).then(restart).then(loseRow)
    .then(answer).then(settle(true, true)).then(removeExpired(true))
    .then(check(s.marker and s.local == -1 and s.known == cold and not(target)))

  run expiryDuringRecoveryTest = start("paused").then(refresh).then(sample(true)).then(recover)
    .then(check(not(s.fetch.expired))).then(expire).then(reply).then(settle(true, true))
    .then(check(s.marker and s.local == 0 and s.known == cold)).then(restart)
    .then(answer).then(settle(true, true)).then(removeExpired(true))
    .then(check(s.local == -1 and s.outcome == "paused" and s.checkpoint and not(target)))

  run missingRowTest = start("ended").then(warm).then(loseRow).then(invalidate).then(miss)
    .then(probe).then(probe).then(refresh).then(failProbe)
    .then(check(s.known == missing(1) and s.local == 1 and not(s.marker) and not(target)))
    .then(refresh).then(compare).then(restore).then(deliverProbe)
    .then(check(s.known == missing(1) and s.source.stamp == first))
    .then(invalidate).then(warm).then(check(s.known == first and not(target)))
    .then(loseRow).then(invalidate).then(miss).then(restart).then(check(target and s.local == 1))
    .then(readHistory).then(evict).then(deliverMiss(true)).then(check(s.known == cold and not(target)))

  run failedRecoveryTest = start("ended").then(refresh).then(failFetch)
    .then(check(target and s.local == 0)).then(answer).then(settle(false, true))
    .then(check(s.local == 0 and s.known == cold and target))
    .then(answer).then(settle(true, false)).then(check(s.known == cold and s.local == 0 and target))
    .then(refresh).then(sample(true)).then(loseRow).then(recover)
    .then(check(s.fetch == idleFetch and target)).then(refresh).then(sample(false))
    .then(check(s.fetch == idleFetch and target)).then(readHistory).then(deliverMiss(false))
    .then(check(s.known == cold and target)).then(readHistory).then(restore).then(deliverMiss(true))
    .then(check(s.local == 0 and s.known == missing(1) and not(target)))
    .then(probe).then(check(target)).then(warm).then(check(s.local == 1 and s.known == first))

  run workingSetTest = start("ended").then(answer).then(evict).then(refresh).then(install)
    .then(check(s.local == 1 and s.known == first and not(target)))
    .then(refresh).then(check(s.known == cold and s.probe == idleProbe and s.fetch == idleFetch))

  run lateCancellationTest = start("paused").then(loseRow).then(miss).then(probe)
    .then(check(s.checkpoint and s.local == 0 and s.known == missing(1)))
    .then(refresh).then(checkRow).then(expire).then(checkMarker).then(deliverProbe)
    .then(check(target and s.known == cold)).then(answer).then(check(s.fetch.expired and not(s.source.row)))
    .then(cancel).then(evict).then(settle(true, true)).then(removeExpired(true)).then(restart)
    .then(check(s.marker and s.local == -1 and s.outcome == "cancelled" and not(s.checkpoint)))

  run holdBypassTest = start("heldPaused").then(check(s.local == -1 and target)).then(warm)
    .then(check(s.held and s.known == first and target)).then(refresh).then(save(1))
    .then(compare).then(sample(true)).then(recover).then(reply).then(install)
    .then(check(not(s.held) and s.known == s.source.stamp and s.outcome == "hostLost"))
    .then(deliverProbe).then(check(s.known == cold and s.local == 2 and target))

  run heldExpiryTest = start("heldPaused").then(warm).then(expire).then(answer)
    .then(settle(true, true)).then(removeExpired(true))
    .then(check(s.marker and s.local == -1 and s.known == first and s.held and target))
    .then(compare).then(deliverProbe).then(check(s.known == cold and target))

  run holdOwnerTest = start("heldEnded").then(answer).then(settle(false, true))
    .then(check(s.held and s.local == -1)).then(replaceRunner).then(warm)
    .then(check(s.held and s.known.instance == 2 and target and s.outcome == "hostLost"))

  run holdCleanupTest = start("heldRunning").then(refresh).then(sample(false)).then(recover)
    .then(reply).then(install).then(check(s.held and s.known == cold and s.local == 1 and target))
    .then(save(1)).then(answer).then(settle(true, false))
    .then(check(not(s.held) and s.local == 1 and s.known == cold and target and s.outcome == "hostLost"))

  run holdAbsenceTest = start("heldUnclean").then(warm)
    .then(check(s.held and s.known == cold and target)).then(loseRow)
    .then(readHistory).then(check(s.held and s.known == cold and target and s.fetch == idleFetch))
    .then(refresh).then(absenceProof(2)).then(check(s.held and target))
    .then(refresh).then(absenceProof(1)).then(check(not(s.held) and s.outcome == "hostLost"))
    .then(miss).then(restore).then(invalidate).then(warm)
    .then(check(s.known == cold and target and s.local == 1 and not(s.held)))

  action skipped(kind: str): bool = start(kind).then(refresh)
    .then(check(not(target) and s.fetch == idleFetch and s.probe == idleProbe))
  run cpuHoldTest = skipped("cpuHold")
  run lostLeaseTest = skipped("lostLease")
  run missingAttemptTest = skipped("noAttempt")
  run activeJobTest = skipped("active")
  run missingLocalTest = skipped("empty")
}
