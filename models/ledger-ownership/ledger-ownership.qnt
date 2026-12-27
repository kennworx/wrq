// Two hosts (1, 2), two regular jobs (1, 2), one steal placeholder ("steal"),
// and one retired placement ("lost"). Models the ownership invariant between
// host ledger reservations (running + frozen) and coordinator state (jobs,
// peer_executor placeholders, retired_placements, pool queue metadata), plus
// forget_ended_beyond pruning and restart orphan reaping (reap_orphaned_pool_entries).
//
// Invariants checked:
// - inv_forget_never_orphans: forget_ended_beyond never drops a job that still
//   holds a running or frozen ledger reservation on any host.
// - inv_reconciled_ownership: after restartReap (reconciled == true), every
//   active ledger entry (running or frozen) on every host has a live owner on
//   that host.
// - inv_live_owners_preserved: restartReap never drops a reservation owned by
//   a live Running/Stopping job, an Ended job with a hold, a live steal
//   placeholder on that host, or a live retired placement on that host.
// - inv_queue_metadata_preserved: restartReap never strips poolQueue metadata
//   from a Queued job or from an entry live on another host.
module ledger_ownership {
  val HOSTS = Set(1, 2)
  val JOB_IDS = Set("j1", "j2")
  val ALL_IDS = Set("j1", "j2", "steal", "lost")

  type Job = {
    present: bool,
    phase: str,        // "Queued" | "Running" | "Stopping" | "Ended"
    host: int,         // 0 = none, 1 or 2
    startConfirmed: bool,
    hostLostHold: bool,
    lostLoadHold: bool
  }
  type Placeholder = { active: bool, host: int }
  type Retired = { active: bool, host: int }
  type HostLedger = { running: Set[str], frozen: Set[str] }

  type State = {
    jobs: str -> Job,
    placeholder: Placeholder,
    retired: Retired,
    ledgers: int -> HostLedger,
    poolQueue: Set[str],       // ids in pool.fifo / pool.critical / pending_starts
    reconciled: bool,          // true immediately after restartReap (before new faults)
    prunedWhileActive: bool,   // latch if forgetEnded ever dropped a job holding a reservation
    droppedLiveOwner: bool,    // latch if restartReap ever dropped a live owner's reservation
    strippedLiveQueue: bool    // latch if restartReap ever stripped poolQueue of a live/queued job
  }

  var st: State

  pure val emptyJob = {
    present: false, phase: "Queued", host: 0, startConfirmed: false,
    hostLostHold: false, lostLoadHold: false
  }
  pure val emptyLedger = { running: Set(), frozen: Set() }

  action init = {
    st' = {
      jobs: JOB_IDS.mapBy(_ => emptyJob),
      placeholder: { active: false, host: 0 },
      retired: { active: false, host: 0 },
      ledgers: HOSTS.mapBy(_ => emptyLedger),
      poolQueue: Set(),
      reconciled: true,
      prunedWhileActive: false,
      droppedLiveOwner: false,
      strippedLiveQueue: false
    }
  }

  pure def activeOn(s: State, h: int): Set[str] =
    s.ledgers.get(h).running.union(s.ledgers.get(h).frozen)

  pure def activeAny(s: State): Set[str] =
    activeOn(s, 1).union(activeOn(s, 2))

  // Mirrors State::job_holds_running_reservation(job, host) in model.rs.
  pure def jobHoldsOn(j: Job, h: int): bool =
    j.present and
    (h == 0 or j.host == h) and
    (j.phase == "Running" or j.phase == "Stopping" or
      (j.phase == "Ended" and (j.hostLostHold or j.lostLoadHold)))

  // Mirrors State::pool_reservation_is_live(pool, key, host) in model.rs.
  pure def isLiveOn(s: State, id: str, h: int): bool =
    if (JOB_IDS.contains(id)) jobHoldsOn(s.jobs.get(id), h)
    else if (id == "steal") s.placeholder.active and (h == 0 or s.placeholder.host == h)
    else s.retired.active and (h == 0 or s.retired.host == h)

  pure def keepPoolQueue(s: State, id: str): bool =
    isLiveOn(s, id, 0) or
    (JOB_IDS.contains(id) and s.jobs.get(id).present and s.jobs.get(id).phase == "Queued")

  // Submit a job into the pool queue.
  action submitJob(id: str): bool = {
    val j = st.jobs.get(id)
    all {
      JOB_IDS.contains(id),
      not(j.present),
      st' = {
        ...st,
        jobs: st.jobs.set(id, { ...emptyJob, present: true, phase: "Queued", host: 0 }),
        poolQueue: st.poolQueue.union(Set(id)),
      }
    }
  }

  // Admit a queued job onto host h.
  action admitJob(id: str, h: int): bool = {
    val j = st.jobs.get(id)
    val l = st.ledgers.get(h)
    all {
      JOB_IDS.contains(id),
      HOSTS.contains(h),
      j.present,
      j.phase == "Queued",
      not(activeOn(st, h).contains(id)),
      st' = {
        ...st,
        jobs: st.jobs.set(id, { ...j, phase: "Running", host: h, startConfirmed: false }),
        ledgers: st.ledgers.set(h, { ...l, running: l.running.union(Set(id)) }),
      }
    }
  }

  // Confirm that a running job has started on its host (clears awaits_start_confirmation).
  action confirmStart(id: str): bool = {
    val j = st.jobs.get(id)
    all {
      JOB_IDS.contains(id),
      j.present,
      j.phase == "Running",
      not(j.startConfirmed),
      st' = {
        ...st,
        jobs: st.jobs.set(id, { ...j, startConfirmed: true }),
      }
    }
  }

  // Runner replies safe_to_release (no attempt state on disk and zero containers on host).
  // Mirrors proves_absence in pool_service.rs: an unconfirmed start requires explicit
  // start_refused proof from the same runner instance; once start is confirmed, any
  // safe_to_release from the job's host recovers the lost job and releases its ledger.
  action observeMissingAttempt(id: str, sameInstance: bool, startRefused: bool): bool = {
    val j = st.jobs.get(id)
    val h = j.host
    val safe =
      if (j.startConfirmed) true
      else sameInstance and startRefused
    all {
      JOB_IDS.contains(id),
      j.present,
      j.phase == "Running" or j.phase == "Stopping",
      HOSTS.contains(h),
      safe,
      val l = st.ledgers.get(h)
      st' = {
        ...st,
        jobs: st.jobs.set(id, { ...j, phase: "Ended", hostLostHold: false, lostLoadHold: false }),
        ledgers: st.ledgers.set(h, {
          running: l.running.exclude(Set(id)),
          frozen: l.frozen.exclude(Set(id)),
        }),
        poolQueue: st.poolQueue.exclude(Set(id)),
      }
    }
  }

  // Move a running reservation on host h into frozen (overload freeze).
  action freezeJob(id: str, h: int): bool = {
    val l = st.ledgers.get(h)
    all {
      JOB_IDS.contains(id),
      HOSTS.contains(h),
      l.running.contains(id),
      st' = {
        ...st,
        ledgers: st.ledgers.set(h, {
          running: l.running.exclude(Set(id)),
          frozen: l.frozen.union(Set(id)),
        }),
      }
    }
  }

  // Normal job completion: releases ledger reservation and poolQueue, or retains explicit hold.
  action endJob(id: str, holdLostCpu: bool, holdLostLoad: bool): bool = {
    val j = st.jobs.get(id)
    val h = j.host
    val keepHold = holdLostCpu or holdLostLoad
    all {
      JOB_IDS.contains(id),
      j.present,
      j.phase == "Running" or j.phase == "Stopping",
      HOSTS.contains(h),
      // lostLoadHold only applies when the job is frozen on its host.
      not(holdLostLoad) or st.ledgers.get(h).frozen.contains(id),
      val l = st.ledgers.get(h)
      val nextLedger =
        if (keepHold) l
        else { running: l.running.exclude(Set(id)), frozen: l.frozen.exclude(Set(id)) }
      val nextQueue = if (keepHold) st.poolQueue else st.poolQueue.exclude(Set(id))
      st' = {
        ...st,
        jobs: st.jobs.set(id, {
          ...j, phase: "Ended", hostLostHold: holdLostCpu, lostLoadHold: holdLostLoad
        }),
        ledgers: st.ledgers.set(h, nextLedger),
        poolQueue: nextQueue,
      }
    }
  }

  // Fault injection: models a crash/bug where a job ends or moves without releasing its
  // ledger reservation, or a stale synthetic entry is left on a host before restart.
  action injectLeak(id: str, h: int): bool = {
    val l = st.ledgers.get(h)
    all {
      ALL_IDS.contains(id),
      HOSTS.contains(h),
      not(activeOn(st, h).contains(id)),
      st' = {
        ...st,
        ledgers: st.ledgers.set(h, { ...l, running: l.running.union(Set(id)) }),
        reconciled: false,
      }
    }
  }

  // Fault injection: job ends without releasing its ledger entry (the pve2 crash bug).
  action crashEndLeak(id: str): bool = {
    val j = st.jobs.get(id)
    all {
      JOB_IDS.contains(id),
      j.present,
      j.phase == "Running",
      st' = {
        ...st,
        jobs: st.jobs.set(id, { ...j, phase: "Ended", hostLostHold: false, lostLoadHold: false }),
        reconciled: false,
      }
    }
  }

  // Reserve or release a steal placeholder on host h.
  action reserveSteal(h: int): bool = {
    val l = st.ledgers.get(h)
    all {
      HOSTS.contains(h),
      not(st.placeholder.active),
      not(activeOn(st, h).contains("steal")),
      st' = {
        ...st,
        placeholder: { active: true, host: h },
        ledgers: st.ledgers.set(h, { ...l, running: l.running.union(Set("steal")) }),
      }
    }
  }

  action releaseSteal(leakLedger: bool): bool = {
    val h = st.placeholder.host
    all {
      st.placeholder.active,
      HOSTS.contains(h),
      val l = st.ledgers.get(h)
      val nextLedger =
        if (leakLedger) l
        else { running: l.running.exclude(Set("steal")), frozen: l.frozen.exclude(Set("steal")) }
      st' = {
        ...st,
        placeholder: { active: false, host: 0 },
        ledgers: st.ledgers.set(h, nextLedger),
        reconciled: if (leakLedger) false else st.reconciled,
      }
    }
  }

  // Reserve or expire a retired placement (!lost:<attempt>) on host h.
  action retirePlacement(h: int): bool = {
    val l = st.ledgers.get(h)
    all {
      HOSTS.contains(h),
      not(st.retired.active),
      not(activeOn(st, h).contains("lost")),
      st' = {
        ...st,
        retired: { active: true, host: h },
        ledgers: st.ledgers.set(h, { ...l, running: l.running.union(Set("lost")) }),
      }
    }
  }

  action expireRetired(leakLedger: bool): bool = {
    val h = st.retired.host
    all {
      st.retired.active,
      HOSTS.contains(h),
      val l = st.ledgers.get(h)
      val nextLedger =
        if (leakLedger) l
        else { running: l.running.exclude(Set("lost")), frozen: l.frozen.exclude(Set("lost")) }
      st' = {
        ...st,
        retired: { active: false, host: 0 },
        ledgers: st.ledgers.set(h, nextLedger),
        reconciled: if (leakLedger) false else st.reconciled,
      }
    }
  }

  // Mirrors State::forget_ended_beyond in model.rs: never forgets a job still in running/frozen.
  action forgetEnded(id: str): bool = {
    val j = st.jobs.get(id)
    val holdsLedger = activeAny(st).contains(id)
    all {
      JOB_IDS.contains(id),
      j.present,
      j.phase == "Ended",
      not(j.hostLostHold),
      not(j.lostLoadHold),
      not(holdsLedger),
      st' = {
        ...st,
        jobs: st.jobs.set(id, emptyJob),
        prunedWhileActive: st.prunedWhileActive or holdsLedger,
      }
    }
  }

  // Mirrors State::reap_orphaned_pool_entries in model.rs on coordinator restart.
  action restartReap: bool = {
    val keep1 = activeOn(st, 1).filter(id => isLiveOn(st, id, 1))
    val keep2 = activeOn(st, 2).filter(id => isLiveOn(st, id, 2))
    val nextL1 = {
      running: st.ledgers.get(1).running.intersect(keep1),
      frozen: st.ledgers.get(1).frozen.intersect(keep1),
    }
    val nextL2 = {
      running: st.ledgers.get(2).running.intersect(keep2),
      frozen: st.ledgers.get(2).frozen.intersect(keep2),
    }
    val reaped1 = activeOn(st, 1).exclude(keep1)
    val reaped2 = activeOn(st, 2).exclude(keep2)
    val allReaped = reaped1.union(reaped2)
    val dropFromQueue = allReaped.filter(id => not(keepPoolQueue(st, id)))
    val nextQueue = st.poolQueue.exclude(dropFromQueue)
    val badDropLive =
      reaped1.exists(id => isLiveOn(st, id, 1)) or
      reaped2.exists(id => isLiveOn(st, id, 2))
    val badStripQueue =
      dropFromQueue.exists(id => keepPoolQueue(st, id))
    st' = {
      ...st,
      ledgers: Map(1 -> nextL1, 2 -> nextL2),
      poolQueue: nextQueue,
      reconciled: true,
      droppedLiveOwner: st.droppedLiveOwner or badDropLive,
      strippedLiveQueue: st.strippedLiveQueue or badStripQueue,
    }
  }

  action step = {
    nondet id = JOB_IDS.oneOf()
    nondet anyId = ALL_IDS.oneOf()
    nondet h = HOSTS.oneOf()
    nondet b1 = Set(false, true).oneOf()
    nondet b2 = Set(false, true).oneOf()
    any {
      submitJob(id),
      admitJob(id, h),
      confirmStart(id),
      observeMissingAttempt(id, b1, b2),
      freezeJob(id, h),
      endJob(id, b1, b2),
      injectLeak(anyId, h),
      crashEndLeak(id),
      reserveSteal(h),
      releaseSteal(b1),
      retirePlacement(h),
      expireRetired(b1),
      forgetEnded(id),
      restartReap,
    }
  }

  val inv_forget_never_orphans = not(st.prunedWhileActive)
  val inv_live_owners_preserved = not(st.droppedLiveOwner)
  val inv_queue_metadata_preserved = not(st.strippedLiveQueue)
  val inv_reconciled_ownership =
    st.reconciled implies
      HOSTS.forall(h => activeOn(st, h).forall(id => isLiveOn(st, id, h)))

  // r[verify jobs.ledger-ownership]
  val inv_safety =
    inv_forget_never_orphans and
    inv_live_owners_preserved and
    inv_queue_metadata_preserved and
    inv_reconciled_ownership

  // Trace 1: Ended job with leaked reservation cannot be forgotten until reaped on restart.
  run forgetGuardedTest = {
    init
      .then(submitJob("j1"))
      .then(admitJob("j1", 1))
      .then(crashEndLeak("j1"))
      .expect(activeOn(st, 1).contains("j1"))
      .then(restartReap)
      .expect(not(activeOn(st, 1).contains("j1")) and inv_safety)
      .then(forgetEnded("j1"))
      .expect(not(st.jobs.get("j1").present) and inv_safety)
  }

  // Trace 2: Restart reaps missing/ended/stale orphans while preserving live job, steal, and retired.
  run restartReapsOrphansPreservesLiveTest = {
    init
      .then(submitJob("j1"))
      .then(admitJob("j1", 1))
      .then(submitJob("j2"))
      .then(admitJob("j2", 2))
      .then(crashEndLeak("j2"))
      .then(reserveSteal(1))
      .then(retirePlacement(1))
      .then(injectLeak("steal", 2))
      .then(injectLeak("lost", 2))
      .then(restartReap)
      .expect(activeOn(st, 1) == Set("j1", "steal", "lost") and activeOn(st, 2) == Set() and inv_safety)
  }

  // Trace 3: Restart preserves poolQueue metadata for a Queued job with a stale ledger entry.
  run restartPreservesQueuedMetadataTest = {
    init
      .then(submitJob("j1"))
      .then(injectLeak("j1", 1))
      .then(restartReap)
      .expect(activeOn(st, 1) == Set() and st.poolQueue.contains("j1") and inv_safety)
  }

  // Trace 4: Frozen job with lostLoadHold is preserved on restart; frozen orphan is reaped.
  run frozenHoldPreservedAndOrphanReapedTest = {
    init
      .then(submitJob("j1"))
      .then(admitJob("j1", 1))
      .then(freezeJob("j1", 1))
      .then(endJob("j1", false, true))
      .then(submitJob("j2"))
      .then(admitJob("j2", 2))
      .then(freezeJob("j2", 2))
      .then(endJob("j2", false, false))
      .then(injectLeak("j2", 2))
      .then(restartReap)
      .expect(st.ledgers.get(1).frozen == Set("j1") and activeOn(st, 2) == Set() and inv_safety)
  }

  // Trace 5: Wrong-host stale reservation is reaped without touching live host or poolQueue.
  run wrongHostReapPreservesLiveHostTest = {
    init
      .then(submitJob("j1"))
      .then(admitJob("j1", 2))
      .then(injectLeak("j1", 1))
      .then(restartReap)
      .expect(activeOn(st, 1) == Set() and activeOn(st, 2) == Set("j1") and st.poolQueue.contains("j1") and inv_safety)
  }

  // Trace 6: Confirmed running job whose runner lost state/reconfigured recovers on safe_to_release
  // even with a new runner instance and startRefused == false.
  run confirmedMissingAttemptRecoversTest = {
    init
      .then(submitJob("j1"))
      .then(admitJob("j1", 2))
      .then(confirmStart("j1"))
      .then(observeMissingAttempt("j1", false, false))
      .expect(st.jobs.get("j1").phase == "Ended" and activeOn(st, 2) == Set() and inv_safety)
  }
}
